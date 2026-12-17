// Starts the two conformance servers: real Effect on Node, and the Rust one.
import { spawn, type ChildProcess } from "node:child_process";
import * as Http from "node:http";
import * as Path from "node:path";
import { createInterface } from "node:readline";
import { fileURLToPath } from "node:url";

const here = Path.dirname(fileURLToPath(import.meta.url));
export const repoRoot = Path.resolve(here, "../..");

export interface Server {
	readonly name: "effect" | "rust";
	readonly baseUrl: string;
	readonly port: number;
	readonly stop: () => void;
}

const waitForPort = (child: ChildProcess, name: string) =>
	new Promise<number>((resolve, reject) => {
		let stderr = "";
		child.stderr?.on("data", (chunk) => (stderr += chunk));
		child.once("exit", (code) => reject(new Error(`${name} server exited (${code}):\n${stderr}`)));
		const lines = createInterface({ input: child.stdout! });
		lines.once("line", (line) => {
			lines.close();
			resolve((JSON.parse(line) as { port: number }).port);
		});
	});

const start = async (
	name: Server["name"],
	command: string,
	args: Array<string>,
): Promise<Server> => {
	const child = spawn(command, args, { cwd: repoRoot, stdio: ["ignore", "pipe", "pipe"] });
	const port = await waitForPort(child, name);
	return { name, port, baseUrl: `http://127.0.0.1:${port}`, stop: () => child.kill() };
};

export const startEffect = () => start("effect", process.execPath, [Path.join(here, "server.ts")]);

// Builds first so the port line is not raced by cargo's own output.
export const startRust = () =>
	start("rust", "cargo", [
		"run",
		"--quiet",
		"-p",
		"rsfx-core",
		"--features",
		"http-api",
		"--example",
		"http_api_conformance",
	]);

export interface ProbeRequest {
	readonly method: string;
	readonly path: string;
	readonly headers?: Record<string, string>;
	readonly body?: string;
	readonly bodyJson?: unknown;
	readonly bodyBase64?: string;
	/** Send the body chunked, with no `content-length`. */
	readonly chunked?: boolean;
}

export interface ProbeResponse {
	readonly status: number;
	readonly headers: Record<string, string>;
	readonly body: string;
	readonly bodyBase64: string;
}

const bodyOf = (req: ProbeRequest): Buffer | undefined =>
	req.bodyBase64 !== undefined
		? Buffer.from(req.bodyBase64, "base64")
		: req.bodyJson !== undefined
			? Buffer.from(JSON.stringify(req.bodyJson))
			: req.body !== undefined
				? Buffer.from(req.body)
				: undefined;

// node:http rather than fetch, so the request carries only the headers a case names.
export const send = (server: Server, req: ProbeRequest) =>
	new Promise<ProbeResponse>((resolve, reject) => {
		const body = bodyOf(req);
		const headers: Record<string, string> = { ...req.headers };
		if (body !== undefined && !req.chunked) headers["content-length"] = String(body.length);
		const request = Http.request(
			{
				host: "127.0.0.1",
				port: server.port,
				method: req.method,
				path: req.path,
				headers,
				agent: false,
			},
			(res) => {
				const chunks: Array<Buffer> = [];
				res.on("data", (chunk: Buffer) => chunks.push(chunk));
				res.on("end", () => {
					const buffer = Buffer.concat(chunks);
					const responseHeaders: Record<string, string> = {};
					for (const [key, value] of Object.entries(res.headers)) {
						responseHeaders[key] = Array.isArray(value) ? value.join(", ") : String(value);
					}
					// A keep-alive request would otherwise leave its socket open.
					request.destroy();
					resolve({
						status: res.statusCode ?? 0,
						headers: responseHeaders,
						body: buffer.toString("utf8"),
						bodyBase64: buffer.toString("base64"),
					});
				});
				res.on("error", reject);
			},
		);
		request.on("error", reject);
		if (req.chunked && body !== undefined) {
			request.write(body.subarray(0, body.length / 2));
			request.end(body.subarray(body.length / 2));
		} else request.end(body);
	});

// Framing and connection headers differ between Node and hyper without the caller noticing.
const transportHeaders = new Set([
	"date",
	"connection",
	"keep-alive",
	"transfer-encoding",
	"content-length",
]);

export const relevantHeaders = (headers: Record<string, string>) =>
	Object.fromEntries(
		Object.entries(headers)
			.filter(([key]) => !transportHeaders.has(key))
			.sort(([a], [b]) => a.localeCompare(b)),
	);

// JSON bodies compare as the value `JSON.parse` gives a caller (so `3.0` equals `3`), keeping key
// order, unless `rawBody` asks for the exact text.
const normalizeBody = (response: ProbeResponse, rawBody: boolean) => {
	const contentType = response.headers["content-type"] ?? "";
	if (!rawBody && /json/.test(contentType) && !/ndjson/.test(contentType)) {
		try {
			return JSON.stringify(JSON.parse(response.body));
		} catch {
			return response.body;
		}
	}
	return response.bodyBase64 === Buffer.from(response.body).toString("base64")
		? response.body
		: `base64:${response.bodyBase64}`;
};

export const comparable = (response: ProbeResponse, rawBody = false) => ({
	status: response.status,
	headers: relevantHeaders(response.headers),
	body: normalizeBody(response, rawBody),
});
