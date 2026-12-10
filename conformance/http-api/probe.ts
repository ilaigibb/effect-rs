// Sends HTTP requests to the real Effect server and the Rust server and diffs the answers.
//
//   node conformance/http-api/probe.ts                      every case in cases/*.json
//   node conformance/http-api/probe.ts GET /users/1 -H "x-a: b" -d '{"a":1}'
//   node conformance/http-api/probe.ts --only effect ...    one server, no diff
import * as Fs from "node:fs";
import * as Path from "node:path";
import { fileURLToPath } from "node:url";
import { isDeepStrictEqual } from "node:util";
import {
  comparable,
  send,
  startEffect,
  startRust,
  type ProbeRequest,
  type ProbeResponse,
  type Server,
} from "./servers.ts";

export interface Case extends ProbeRequest {
  readonly name: string;
  /** A difference we know about and have not fixed, with the reason. Still printed. */
  readonly knownDiff?: string;
  /** Compare the body text byte for byte instead of as parsed JSON. */
  readonly rawBody?: boolean;
}

export const casesDir = Path.join(Path.dirname(fileURLToPath(import.meta.url)), "cases");

export const loadCases = (): Array<Case> =>
  Fs.readdirSync(casesDir)
    .filter((file) => file.endsWith(".json"))
    .sort()
    .flatMap((file) =>
      (JSON.parse(Fs.readFileSync(Path.join(casesDir, file), "utf8")) as Array<Case>).map((c) => ({
        ...c,
        name: `${file.replace(/\.json$/, "")}: ${c.name}`,
      })),
    );

const parseArgs = (args: Array<string>) => {
  let only: Server["name"] | undefined;
  const rest: Array<string> = [];
  const headers: Record<string, string> = {};
  let body: string | undefined;
  for (let i = 0; i < args.length; i++) {
    const arg = args[i];
    if (arg === "--only") only = args[++i] as Server["name"];
    else if (arg === "-H") {
      const header = args[++i];
      const colon = header.indexOf(":");
      headers[header.slice(0, colon).trim().toLowerCase()] = header.slice(colon + 1).trim();
    } else if (arg === "-d") body = args[++i];
    else rest.push(arg);
  }
  const request: ProbeRequest | undefined =
    rest.length === 0
      ? undefined
      : { method: rest[0].toUpperCase(), path: rest[1] ?? "/", headers, body };
  return { only, request };
};

const show = (name: string, response: ProbeResponse, rawBody?: boolean) => {
  const c = comparable(response, rawBody);
  console.log(`--- ${name}: ${c.status}`);
  for (const [key, value] of Object.entries(c.headers)) console.log(`${key}: ${value}`);
  console.log(c.body);
};

const main = async () => {
  const { only, request } = parseArgs(process.argv.slice(2));
  const servers = await Promise.all(
    only === "effect"
      ? [startEffect()]
      : only === "rust"
        ? [startRust()]
        : [startEffect(), startRust()],
  );
  try {
    const cases: Array<Case> = request ? [{ name: "request", ...request }] : loadCases();
    let failed = 0;
    let known = 0;
    for (const c of cases) {
      const responses = await Promise.all(servers.map((server) => send(server, c)));
      const [first, second] = responses.map((response) => comparable(response, c.rawBody));
      const same = second === undefined || isDeepStrictEqual(first, second);
      // A known difference that no longer differs fails too, so its mark gets removed.
      const verdict =
        servers.length === 1
          ? "ONLY"
          : same
            ? c.knownDiff
              ? "FIXED"
              : "SAME"
            : c.knownDiff
              ? "KNOWN"
              : "DIFF";
      if (verdict === "KNOWN") known++;
      else if (verdict === "DIFF" || verdict === "FIXED") failed++;
      if (request || verdict !== "SAME") {
        console.log(
          `${verdict} ${c.name}: ${c.method} ${c.path}${c.knownDiff ? ` (${c.knownDiff})` : ""}`,
        );
        responses.forEach((response, i) => show(servers[i].name, response, c.rawBody));
      }
    }
    if (!request) {
      console.log(
        `${cases.length - failed - known}/${cases.length} cases match, ${known} known differences, ${failed} failures`,
      );
    }
    process.exitCode = failed === 0 ? 0 : 1;
  } finally {
    for (const server of servers) server.stop();
  }
};

if (process.argv[1] && Path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  await main();
}
