// Every case in cases/*.json gets the same answer from the real Effect server and the Rust one.
import { isDeepStrictEqual } from "node:util";
import { afterAll, beforeAll, expect, test } from "vite-plus/test";
import { loadCases } from "./probe.ts";
import { comparable, send, startEffect, startRust, type Server } from "./servers.ts";

let servers: Array<Server> = [];

beforeAll(async () => {
	servers = await Promise.all([startEffect(), startRust()]);
}, 300_000);

afterAll(() => {
	for (const server of servers) server.stop();
});

test.each(loadCases().map((c) => [c.name, c] as const))("%s", async (_, c) => {
	const [effect, rust] = await Promise.all(
		servers.map((server) => send(server, c)).map(async (r) => comparable(await r, c.rawBody)),
	);
	if (c.knownDiff === undefined) expect(rust).toEqual(effect);
	// A known difference that went away must lose its mark.
	else expect(isDeepStrictEqual(rust, effect), `still differs: ${c.knownDiff}`).toBe(false);
});

// The cases ignore `connection`, but Effect closes it after some 413s and not others. Node's
// `agent: false` asks for `close` itself, so these ask to keep it alive.
test.each([
	["at maxBytes", "0123456789abcdef", true],
	["past maxBytes by content-length", "0123456789abcdefg", false],
	["past maxBytes as the handler reads it", "0123456789abcdefg", true],
] as const)("a byte stream read whole %s", async (_, body, chunked) => {
	const request = {
		method: "POST",
		path: "/misc/stream/size",
		headers: { "content-type": "application/octet-stream", connection: "keep-alive" },
		body,
		chunked,
	};
	const [effect, rust] = await Promise.all(
		servers.map(async (server) => {
			const response = await send(server, request);
			return { status: response.status, closes: response.headers.connection === "close" };
		}),
	);
	expect(rust).toEqual(effect);
});

// An echo answers before it reads past `maxBytes`, so its response fails mid-stream.
test("a chunked echo past maxBytes fails mid-stream", async () => {
	const request = {
		method: "POST",
		path: "/misc/stream",
		headers: { "content-type": "application/octet-stream" },
		body: "0123456789abcdefg",
		chunked: true,
	};
	for (const server of servers) await expect(send(server, request)).rejects.toThrow("aborted");
});
