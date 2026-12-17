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

// The cases ignore `connection`; a body past `maxBytes` must still close it, as Effect does.
test("a chunked byte stream past maxBytes is a 413 that closes the connection", async () => {
	const request = {
		method: "POST",
		path: "/misc/stream/size",
		headers: { "content-type": "application/octet-stream" },
		body: "0123456789abcdefg",
		chunked: true,
	};
	for (const server of servers) {
		const response = await send(server, request);
		expect([server.name, response.status, response.headers.connection]).toEqual([
			server.name,
			413,
			"close",
		]);
	}
});
