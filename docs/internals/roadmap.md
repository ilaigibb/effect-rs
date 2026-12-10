# Roadmap

What we plan to build, and roughly in what order. This is a list of ideas, not an implementation plan. When something is built, delete it. When a decision changes, rewrite it.

## The goal

Make Rust and TypeScript Effect work together like one language, and make everything that uses Rust feel like TypeScript while staying Rust.

1. **Types cross.** Write a schema once, in either language, and get the other language's type with the same rules.
2. **Calls cross.** TypeScript calls Rust like a normal Effect service. Rust calls TypeScript the same way. Typed errors, streaming, cancel and tracing all work.
3. **Tests cross.** One test run covers both languages.
4. **Tools cross.** One trace, one DevTools, one test setup for both languages.

## 0.1

The commit on `main` that Amberite's one-go port starts from. Not a release: Amberite uses it from git.

1. **The first PR:** `import!` with fail-on-use, RPC servers and clients over WebSocket, HTTP and byte streams, typed errors, streaming, cancel, tracing, Effect's schema checks in Rust, and testing a Rust program from an Effect test.
2. **`@rsfx/platform-tauri`** ([#6](https://github.com/ilaigibb/rsfx/issues/6)): native Tauri IPC in the window, the dev browser tab working with no code, images and files through a custom protocol.
3. **Live lists** ([#2](https://github.com/ilaigibb/rsfx/issues/2)): the current data, then every change, as one stream.
4. **`rsfx::sql`** ([#7](https://github.com/ilaigibb/rsfx/issues/7)).
5. **The differential schema test** ([#5](https://github.com/ilaigibb/rsfx/issues/5)): Rust reading data differently from Effect fails in CI.
6. **Using rsfx from git** ([#3](https://github.com/ilaigibb/rsfx/issues/3)), with Cargo and pnpm.
7. **The restructure, last** ([#1](https://github.com/ilaigibb/rsfx/issues/1)): `rs-effect`, Effect's layout, one crate, no CLI, `@rsfx/codegen` and `@rsfx/vitest`.

## Next

Roughly in this order.

- **One trace and DevTools that see Rust.** Rust's spans join the TypeScript trace across every call, and Rust speaks Effect's DevTools protocol (`effect/devtools`), so Effect DevTools shows a Rust program next to the TypeScript one as if they were one app. Export through OpenTelemetry the way `effect/observability` does.
- **Tests across both languages, one setup.** Grow `@rsfx/vitest` until one config and one `@effect/vitest` run drive every program in an app, whatever its language, with one result.
- **`rsfx::sql`.** `effect/sql` for Rust, wrapping sqlx: rows decode into contract types, every query is a span, a cancelled transaction finishes rolling back before the cancel completes, and migrations run the way `Migrator` does.
- **Reactivity across the bridge.** When Rust changes data, the TypeScript reads that depend on it rerun, the way `effect/reactivity`'s `Reactivity` works inside TypeScript. An Effect UI `Query` then refreshes on a Rust write with no extra code.
- **`rsfx-platform-tauri` / `@rsfx/platform-tauri`.** RPC over Tauri's IPC, named like Effect's platform packages. Each Tauri API the app uses is an RPC service, so in development the same app also runs in a normal browser over a local WebSocket, with only the window frame missing.
- **Rust-home contracts.** Write a regular Rust type with `#[derive(Schema)]` and TypeScript imports it through `@rsfx/codegen`, so the bridge works both ways.
- **More of Effect's schema in Rust.** `Date`, `ReadonlySet`, `ReadonlyMap`, `URL` and `Duration`, and the 11 checks that fail in the generator today.
- **Porting logic, one rung at a time.** What cannot cross fails where it is used, so each rung makes more contracts cross:
  1. Effect's built-in transformations (`NumberFromString`, `Trim`, `DateTimeFromString` and the rest), ported by hand once.
  2. A user's own small checks and transforms, from a small pure subset of TypeScript translated to Rust.
  3. Shared pure functions, imported into Rust with `import!` through the same translator.
- **Sync with a Rust side.** `effect/eventlog` from Rust, so a Rust program keeps a synced copy while it is offline and catches up after. Amberite needs it: a Core's instances must show while that Core is offline.
- **Workflows.** Rust runs the steps of an `effect/workflow` workflow, so a long job survives a crash.
- **Static files.** `HttpStaticServer` and `Etag` in `rsfx::http`, for images and downloads.
- **Docs for humans and agents.** `docs/user/rosetta.md`: each Effect idea next to how you write it in Rust with rsfx, with code that compiles.

## Fast Rust builds

rustc is slow, and that is the biggest cost of choosing Rust. Beyond keeping our own generated code cheap, find out what makes an app's edit-to-run loop fast and make it the default for apps on rsfx: measure the Cranelift backend for dev builds, faster linkers, hot-patching, and how an app splits its crates. Start by measuring Amberite's loop. Theo's [lust](https://github.com/t3dotgg/lust-lang) checks a subset of Rust far faster than `cargo check`, but has no async, proc macros or `unsafe`, so it cannot build an app like Amberite yet. Sharing build output across worktrees, like Amberite's dev runner does, is its own project, not part of rsfx.

## Locked

- **One home per contract.** A contract is written in one language and generated into the other. Never both.
- **Numbers.** `Schema.Int` is `i64` and `Schema.Number` is `f64`. Smaller sizes are opt-in through ready-made schemas (`U8`, `U16`, `U32`). `u64` and `i64` from Rust cross as strings unless marked safe.
- **A crashing handler** behaves like Effect's default. Crash text is scrubbed unless the user plugs in their own handler.
- **Wires.** `effect/rpc` and `effect/http-api`.
- **Transports.** Memory for tests, WebSocket, RPC over HTTP, any open byte stream, and Tauri's IPC ([platform-tauri](./platform-tauri.md)).
- **Layers.** None in Rust. Traits, structs and `Scope`.
- **Tooling.** Cargo, not Buck or Bazel. pnpm, not bun: the tests must run real Effect on real Node. No sccache and no shared target folder.
- **Version skew** is the app's job, not ours.

## Not building

- A CLI. `cargo check` is the check, and the TypeScript side runs through `@rsfx/codegen`.

- Rust in Cloudflare Workers through WebAssembly. Effect is already the fast path there.
- A `Layer` type, a custom executor, or an `Effect<A, E, R>` type in Rust.
- Translating whole Effect programs to Rust.

## Open

- Does Rust report to Effect DevTools itself, or hand its spans to the TypeScript side to forward?

## Test repos

| Repo                  | Role     | Effect |
| --------------------- | -------- | ------ |
| `pingdotgg/t3code`    | Seen     | 4.2.0  |
| `anomalyco/opencode`  | Seen     | 4.1.0  |
| `MapleTechLabs/hazel` | Seen     | 4.2.0  |
| `dxos/dxos`           | Held out | 4.1.5  |

Test repos are not reference repos. Reference repos (`.repos/`) are read to write rsfx. Test repos (`.test-repos/`) are what we run rsfx against.

We never patch or upgrade a test repo. The held-out repo is run by ilai at the end and is never fetched into an agent's worktree.
