# Roadmap

What we plan to build, and roughly in what order. This is a list of ideas, not an implementation plan.

## The goal

Make Rust and TypeScript Effect work together like one language.

1. **Types cross.** Write a schema once, in either language, and get the other language's type with the same rules.
2. **Calls cross.** TypeScript calls Rust like a normal Effect service. Rust calls TypeScript the same way. Typed errors, streaming, cancel and tracing all work.
3. **Tests cross.** One test run covers both languages.

We are not porting code between languages. An agent can do that. We are building the bridge.

## Planned

Roughly in this order.

- **Repo tooling.** One toolchain: Vite+ (`vp`), pnpm and real Node for TypeScript, Cargo and `cargo-nextest` for Rust. A check that runs only what a change touched. One test run for both languages with one merged result. Test rules as lints (no sleeps, no wall-clock time). A worktree setup script.
- **Tests against real Effect.** A small real Effect server and client, and one set of cases that can point at either a TypeScript server or a Rust server. Cases are data files, so both languages read the same ones. Expected values come from real Effect.
- **Tools to look across the bridge.** Make one call by hand and see every message. Compare what the TypeScript server and the Rust server send for the same call.
- **The wire.** A Rust server that real Effect cannot tell from a TypeScript one.
- **The schema compiler.** TypeScript schema to Rust type, and Rust type to TypeScript schema, through Effect's own JSON schema document.
- **Importing contracts.** Rust writes `import!({ Todo } from "@app/contracts/todos")`. Generated code lives only in a readable cache under `target/`, every crate shares one copy, and what cannot cross fails where it is used. TypeScript importing Rust works the same way later.
- **Cheap generated code.** Generated contracts must cost little to compile, in time and memory.
- **The Rust client.** Rust calls a real Effect server.
- **Evals on real apps.** How many of the test repos' real contracts compile and survive a round trip. A score, not a pass or fail.
- **RPC and contract feel.** The trait, the macro, middleware, and how a handler reads. Someone who writes Effect should be happy writing it, and it should still be good Rust.
- **Cancel and cleanup.** `Scope`, `uninterruptible`, and leak checks. Stop a call and wait until it has tidied up. Retries come last, and only if we still want them.
- **Testing for apps built on rsfx.** Helpers so an app can test across both languages as easily as we do.
- **Observability.** One trace across both languages, exported through OpenTelemetry the way `effect/observability` does, with testing helpers on top.
- **Docs for humans and agents.** Includes `docs/rosetta.md`: each Effect idea next to how you write it in Rust with rsfx, with code that compiles.
- **Warm worktrees.** A cold build is 15 seconds today, so we do not seed or share build output. When that passes a minute, bring over Amberite's worktree setup, most likely as its own general tool.

## Locked

- **One home per contract.** A contract is written in one language and generated into the other. Never both.
- **Numbers.** `Schema.Int` is `i64` and `Schema.Number` is `f64`. Smaller sizes are opt-in through ready-made schemas (`U8`, `U16`, `U32`). `u64` and `i64` from Rust cross as strings unless marked safe.
- **A crashing handler** behaves like Effect's default. Crash text is scrubbed unless the user plugs in their own handler.
- **Wires.** `effect/rpc` and `effect/http-api`.
- **Transports.** Memory for tests, WebSocket, RPC over HTTP, any open byte stream, and Tauri's IPC ([platform-tauri](./platform-tauri.md)).
- **Layers.** None in Rust. Traits, structs and `Scope`.
- **Tooling.** Cargo, not Buck or Bazel. pnpm, not bun: the tests must run real Effect on real Node. No sccache and no shared target folder.
- **Version skew** is the app's job, not ours.

## Test repos

| Repo                  | Role     | Effect |
| --------------------- | -------- | ------ |
| `pingdotgg/t3code`    | Seen     | 4.2.0  |
| `anomalyco/opencode`  | Seen     | 4.1.0  |
| `MapleTechLabs/hazel` | Seen     | 4.2.0  |
| `dxos/dxos`           | Held out | 4.1.5  |

Test repos are not reference repos. Reference repos (`.repos/`) are read to write rsfx. Test repos (`.test-repos/`) are what we run rsfx against.

We never patch or upgrade a test repo. The held-out repo is run by ilai at the end and is never fetched into an agent's worktree.

## Not building

- A compiler or porter for logic.
- A `Layer` type, a custom executor, or an `Effect<A, E, R>` type in Rust.
- WebAssembly. Parked until something needs it.

## Open

- Is a thin `rsfx-sql` over sqlx (spans per query, rollback that finishes before a cancel completes) worth having, as `effect/sql`'s counterpart?
- Do the shared pure functions in an app (path safety and friends) get written twice with one shared test file, or compiled once to WebAssembly?
