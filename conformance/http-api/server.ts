// The real Effect server for the conformance HttpApi. Run it with `node conformance/http-api/server.ts`.
// It listens on an ephemeral port and prints `{"port":N}` as its first stdout line.
import { NodeHttpServer, NodeRuntime } from "@effect/platform-node";
import { ByteSize, Effect, Layer, Option, Redacted, Stream } from "effect";
import {
	HttpIncomingMessage,
	HttpRouter,
	HttpServer,
	HttpServerRequest,
	HttpServerResponse,
} from "effect/http";
import { HttpApiBuilder, HttpApiError } from "effect/http-api";
import * as Http from "node:http";
import {
	Api,
	BasicAuth,
	BearerAuth,
	Blocked,
	CurrentUser,
	EmailTaken,
	Gate,
	KeyAuth,
	NoStatusError,
	User,
	UserNotFound,
} from "./api.ts";

const alice = new User({ id: 1, name: "Alice", email: "alice@example.com" });
const bob = new User({ id: 2, name: "Bob" });
const users = [alice, bob];

const findUser = (id: number) => {
	const user = users.find((u) => u.id === id);
	return user ? Effect.succeed(user) : Effect.fail(new UserNotFound({ id }));
};

const UsersLive = HttpApiBuilder.group(Api, "users", (handlers) =>
	handlers
		.handle("get", ({ params }) => findUser(params.id))
		.handle("list", ({ query }) => {
			let result: Array<User> = users.filter(
				(u) => query.search === undefined || u.name.includes(query.search),
			);
			for (const tag of query.tag ?? []) result.push(new User({ id: -1, name: `tag:${tag}` }));
			if (Option.isSome(query.cursor)) {
				result.push(new User({ id: 0, name: `cursor:${query.cursor.value}` }));
			}
			if (query.limit !== undefined) result = result.slice(0, query.limit);
			return Effect.succeed(result);
		})
		.handle("create", ({ payload }) =>
			payload.email === "taken@example.com"
				? Effect.fail(new EmailTaken({ email: payload.email }))
				: Effect.succeed(
						new User({
							id: 3,
							name: payload.name,
							...(payload.email === undefined ? {} : { email: payload.email }),
						}),
					),
		)
		.handle("rename", ({ params, headers, payload }) =>
			params.id === 2
				? Effect.fail(new HttpApiError.Forbidden())
				: Effect.map(
						findUser(params.id),
						(user) => new User({ ...user, name: `${payload.name}#${headers["x-request-id"]}` }),
					),
		)
		.handle("remove", ({ params }) => Effect.asVoid(findUser(params.id))),
);

const MiscLive = HttpApiBuilder.group(Api, "misc", (handlers) =>
	handlers
		.handle("noStatus", () => Effect.fail(new NoStatusError({ reason: "nope" })))
		.handle("defect", () => Effect.die(new Error("boom")))
		.handle("builtin", ({ params }) => {
			switch (params.kind) {
				case "bad":
					return Effect.fail(new HttpApiError.BadRequest());
				case "notfound":
					return Effect.fail(new HttpApiError.NotFound());
				case "conflict":
					return Effect.fail(new HttpApiError.Conflict());
				case "unavailable":
					return Effect.fail(new HttpApiError.ServiceUnavailable());
				case "unauthorized":
					return Effect.fail(new HttpApiError.Unauthorized());
				default:
					return Effect.void;
			}
		})
		.handle("text", ({ payload }) => Effect.succeed(`echo:${payload}`))
		.handle("bytes", ({ payload }) => Effect.succeed(Uint8Array.from(payload).reverse()))
		.handle("stream", ({ payload }) => Effect.succeed(payload))
		.handle("streamSize", ({ payload }) =>
			Stream.runFold(
				payload,
				() => 0,
				(size, chunk) => size + chunk.length,
			).pipe(Effect.map(String)),
		)
		.handle("form", ({ payload }) => Effect.succeed(payload))
		.handle("multi", ({ payload }) => Effect.succeed(payload))
		.handle("search", ({ payload }) => Effect.succeed(payload))
		.handle("status", ({ params }) =>
			params.which === "item"
				? Effect.succeed({ n: 1 })
				: params.which === "form"
					? Effect.succeed({ a: "x" })
					: Effect.void,
		)
		.handle("accepted", () => Effect.void)
		.handle("numbers", ({ params, query }) =>
			Effect.succeed({ sum: params.a + params.b, flag: query.flag ?? false }),
		)
		.handle("ndjson", ({ query }) =>
			Effect.succeed(Stream.range(1, query.count).pipe(Stream.map((n) => ({ n })))),
		)
		.handle("sse", ({ query }) =>
			Effect.succeed(Stream.range(1, query.count).pipe(Stream.map((n) => ({ n })))),
		)
		.handle("gated", () => Effect.void)
		.handle("files", ({ params }) => Effect.succeed(`file:${params["*"]}`))
		.handleRaw("hookPost", ({ params, request }) =>
			Effect.map(Effect.orDie(request.text), (text) =>
				HttpServerResponse.text(`raw:${params.id}:${text}`, { status: 200 }),
			),
		)
		.handle("hookGet", ({ params }) => Effect.succeed(`get:${params.id}`))
		.handle("hookStatic", () => Effect.succeed("static"))
		.handle("sseFail", () =>
			Effect.succeed(
				Stream.make({ n: 1 }).pipe(Stream.concat(Stream.fail(new Blocked({ by: "stream" })))),
			),
		),
);

const SecureLive = HttpApiBuilder.group(Api, "secure", (handlers) =>
	handlers
		.handle("bearer", () => CurrentUser)
		.handle("key", () => CurrentUser)
		.handle("basic", () => CurrentUser)
		.handle("both", () => CurrentUser)
		.handle("item", ({ params }) => findUser(params.id)),
);

const HealthLive = HttpApiBuilder.group(Api, "health", (handlers) =>
	handlers.handle("health", () => Effect.void),
);

const requireToken = (expected: string) =>
	((
		effect: Effect.Effect<unknown, unknown, CurrentUser>,
		{ credential }: { credential: Redacted.Redacted },
	) =>
		Redacted.value(credential) === expected
			? Effect.provideService(effect, CurrentUser, alice)
			: Effect.fail(new HttpApiError.Unauthorized())) as never;

const BearerLive = Layer.succeed(BearerAuth)({ bearer: requireToken("good-token") });
const KeyLive = Layer.succeed(KeyAuth)({
	header: requireToken("good-key"),
	query: requireToken("good-key"),
	cookie: requireToken("good-key"),
});
const BasicLive = Layer.succeed(BasicAuth)({
	basic: (effect, { credential }) =>
		credential.username === "alice" && Redacted.value(credential.password) === "secret"
			? Effect.provideService(effect, CurrentUser, alice)
			: Effect.fail(new HttpApiError.Unauthorized()),
});
const GateLive = Layer.succeed(Gate)((effect) =>
	Effect.flatMap(HttpServerRequest.HttpServerRequest, (request) => {
		const by = request.headers["x-block"];
		return by === undefined ? effect : Effect.fail(new Blocked({ by }));
	}),
);

const ApiLive = HttpApiBuilder.layer(Api).pipe(
	Layer.provide([UsersLive, MiscLive, SecureLive, HealthLive]),
	Layer.provide([BearerLive, KeyLive, BasicLive, GateLive]),
);

// Buffered payloads past this answer 413; `MAX_BODY_SIZE` in the Rust twin matches.
const MaxBodySizeLive = Layer.succeed(HttpIncomingMessage.MaxBodySize)(ByteSize.bytes(1024));

const ServerLive = HttpRouter.serve(ApiLive, { disableListenLog: true, disableLogger: true }).pipe(
	Layer.provide(MaxBodySizeLive),
	Layer.provideMerge(NodeHttpServer.layer(Http.createServer, { port: 0, host: "127.0.0.1" })),
);

const main = Effect.gen(function* () {
	const server = yield* HttpServer.HttpServer;
	const address = server.address;
	if (!("port" in address)) return yield* Effect.die("expected a TCP address");
	process.stdout.write(`${JSON.stringify({ port: address.port })}\n`);
	return yield* Effect.never;
});

NodeRuntime.runMain(Effect.provide(main, ServerLive));
