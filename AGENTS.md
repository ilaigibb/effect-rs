# rsfx

rsfx is the bridge between Rust and TypeScript Effect. A TypeScript Effect app calls a Rust service like any other Effect service, Rust calls TypeScript the same way, and both share one set of contracts.

rsfx is built first for [Amberite](https://github.com/amberitedev/code), so that Amberite can feel like it was written in one language and skip the pains of a monorepo with two. Developers using rsfx should feel like their repo is one language: the two plug directly into one another as if they were the same. Only after it works perfectly for our needs do we start thinking about other users.

Amberite's code today is not what we are building for. Its main branch keeps contracts in Rust and copies them to TypeScript by hand, which is the drift rsfx exists to end: a copy can disagree silently and only break at runtime, in some rare state. Plan for the Amberite we are building toward. Contracts and RPC groups are written once, in TypeScript (their home), and Rust imports them, so both sides share one definition. Changing a contract then fails every piece of code that relies on it at compile time, or regenerates it, never later. When Amberite's code disagrees with this, this wins.

Nothing is released, so there's nothing to migrate. But there are some things, and ways of thinking, we never compromise on.

### 1. The caller cannot tell

Swap a TypeScript Effect service for a Rust one and the TypeScript caller does not notice. Typed errors, streaming, cancel and tracing all behave the same. Real Effect decides whether that is true, not our reading of it.

### 2. Effect in Rust

Rust does not need what Effect did to TypeScript. It is a powerful language that already has most of what Effect adds. We add the missing parts that would make an Effect lover happy. We play to Rust's strengths while hardening the Effect mindset into Rust.

### 3. Fast without compromise

rustc is slow, and it must not get in the way of our work. We make builds, compiles and tests as fast as they can be, and your changes should show that. We also do not slow down the developers who use rsfx: depending on it should cost their build little.

### 4. Shaped like Effect

We like to keep rsfx close to Effect. For any naming or layout question, look up what Effect does first, then do that. Packages and the split between them always match: `effect/rpc` is `rsfx::rpc`, `@effect/vitest` is `@rsfx/vitest`, and a feature lives where the Effect package it comes from lives. Inside a crate, use Effect's file names, type names and logic where they make sense for what we are doing (`RpcServer.ts` as `rpc_server.rs`), and don't force them where they don't. This makes rsfx easier to write, because we know where code belongs by where it lives in Effect. It makes rsfx easier to use, because every user already knows Effect and finds things where they expect.

## A note from ilai

I like ambitious ideas, simple systems, and software that feels obvious. Do not preserve complexity just because it already exists. Do not introduce machinery because it looks architecturally impressive. Understand the real constraint, then fight for the smallest model that makes the correct behavior unsurprising.

Channel both "measure twice, cut once" and "yagni". Fight scope creep. Try to honor the dev's intent in both a minimal and realistic fashion.

The rest of this document is meant to help you navigate the codebase and make changes effectively. Think of these instructions less as "hard rules", more as "good defaults". The developer's preferences should be able to override anything here.

Of note: most rsfx work is done by agents in T3 Code worktrees, several at once, often looping on a goal. Be careful with processes, ports and build folders that belong to another worktree or to the developer.

## A small glossary

We need to be on the same page with terminology. When communicating, use this language:

- **you** means the agent reading this file and changing rsfx.
- **we** and **maintainers** mean ilai and the people building rsfx. This is who you are talking to now.
- **user** means a developer building an app with rsfx.
- **bridge** means everything that crosses between the two languages: the wire and the contracts.
- **wire** means the messages one side sends the other, on any transport. `effect/rpc` is the first wire. `effect/httpapi` is another.
- **contract** means a schema or an RPC group. Every contract has one **home** language. The other language's copy is generated.

## Documentation

To use rsfx, read [`LLMS.md`](LLMS.md).

Most code changes do not need an internal documentation change. Agents can read the code.

- `docs/internals/` is for architectural decisions and their reasons, constraints that span components, and implementation traps that are hard to discover from the source. Before adding a paragraph, ask what a maintainer would get wrong without it. If reading the relevant code answers the question, leave it out.
- Do not document every feature, enumerate fields or methods, narrate control flow, maintain file catalogs, or append PR summaries. Types, tests, and code already record the implementation.
- A local reason the code can't show goes in a short nearby code comment. Use an internal doc when the reasoning crosses boundaries or needs context the code cannot carry well. Link to the relevant source instead of copying it.
- `LLMS.md` teaches an agent to write code with rsfx, as Effect's `LLMS.md` teaches Effect, and is the only user documentation. It covers only what rsfx adds and links to Effect's for the rest. It is generated from `ai-docs/src`, whose examples cargo and tsc check ([ai-docs/README.md](ai-docs/README.md)). When an API it shows changes, update its example.
- `docs/operations/` holds the runbooks for maintainers; [docs/README.md](docs/README.md) indexes them.
- When a documented decision or constraint changes, rewrite or remove the affected text. Do not append another account of the new behavior. A new internal page needs a distinct, durable reason to exist.

## Plans and work artifacts

- The [roadmap](docs/internals/roadmap.md) lists what we plan to build and roughly in what order. It is a list of ideas, not an implementation plan.
- Do not commit implementation plans, research notes, or agent scratch files (keep temporary material outside the worktree).
- Track active maintainer work in its GitHub issue or project item.

## Where code lives

Laid out like Effect's repo: everything under `packages/`, grouped by family (principle 4). Folder names carry no `rsfx-` prefix. When one thing has a Rust half and a TypeScript half, they share a folder: a `Cargo.toml` and a `package.json` side by side, both halves in `src/`, Rust tests in `tests/` and TypeScript ones in `test/`.

- `packages/effect` - the crate `rsfx`, the one users add, as `effect` is one package. On crates.io and in a `Cargo.toml` it is `rs-effx`, since another project has `rsfx` there; code always says `rsfx`. It re-exports `core` at its root, holds `import!`, and its build script generates the Rust copy of every imported TypeScript contract, so every crate imports the same types. Beside it, the npm package `@rsfx/effect` holds the TypeScript half of what the crate serves, such as `WorkflowAnnotations`.
- `packages/effect/core` - the crate `rsfx-core`, everything that isn't generated: `effect`'s root (`Exit`, `Cause`, `Scope`, `Schema`) and each subpath as a module behind a feature (`rpc`, `socket`, `http`, `http_api`, `process`, `sql`). It is separate from `rsfx` only so a contract edit never rebuilds it. rsfx's own crates depend on it under the name `rsfx`, so their code reads `rsfx::...` as a user's does.
- `packages/effect/macros` - the crate `rsfx-macros`: derives, the RPC attribute and `import!`. Keep it thin: macros are the slowest thing to compile. Output always names `::rsfx`.
- `packages/effect/scan` - the crate `rsfx-scan`: finds `import!` calls in Rust source. A crate of its own because the macros and `rsfx-build` both need it, and a macro crate can export nothing else.
- `packages/codegen` - `import!`'s two halves: the npm package `@rsfx/codegen`, which loads TypeScript contracts, and the crate `rsfx-build`, which turns what it reports into Rust under `target/rsfx/`. The same pair runs the other way for `rsfx-codegen rust`: `rsfx-build` finds a crate's schema types and `@rsfx/codegen` writes the crate as a TypeScript package.
- `packages/vitest` - `@rsfx/vitest`, as `@effect/vitest`: `RustProgram` runs a Rust program in a TypeScript test.
- `packages/sql/sqlite` - the crate `rsfx-sql-sqlite`, as `@effect/sql-sqlite-node`.
- `packages/platform/tauri` - `@effect/platform-node`'s place for a Tauri window: the crate `rsfx-platform-tauri`, a Tauri plugin that serves the app's RPC group and Effect's platform services over Tauri's IPC, and `@rsfx/platform-tauri`, its TypeScript half. Its own Cargo workspace, with the sample app in `sample/`, so building rsfx never builds Tauri.
- `ai-docs/` - the source of `LLMS.md`, as Effect's `ai-docs`: a section per feature, with `.rs` and `.ts` examples that compile.
- `conformance/` - TypeScript. The tests against real `effect@4.2.2`.
- `scripts/` - TypeScript run with plain `node`. Repo tooling, such as `ai-docgen.ts`, which writes `LLMS.md`.
- `.repos/` - vendored read-only references: `effect`, `tokio`, and Rust's standard library. Look things up in `.repos/effect` (start at `LLMS.md`) before answering about Effect. Never edit or import from them (`vp run sync:repos` updates them; if sparse-checked-out, read via `git show origin/main:.repos/<path>`).

## Taste

- Reuse what the ecosystem built: `tokio`, `serde`, `tracing`, `thiserror`. Wrap it, never replace it.
- Plain Rust first: `async fn`, `Result`, `?`, traits. `Exit` and `Cause` appear at boundaries only.
- Code enforces boundaries. The crate graph, types, lints and tests beat a written rule. A rule that keeps getting broken becomes a lint, not another line here.
- Loud beats silent. Something we do not support fails at compile time or in the generator, with a message that names the fix. Style gets a warning, not a ban.
- Generated code comes from a build script or a command, never from inside a proc macro.
- Amberite is the first user, never a dependency.
- Nothing is released and nothing is installed. Never plan migrations or backward compatibility.
- Inferred types over annotations. `any` is the enemy; use `unknown` and narrow it safely.
- Default to no comment. Write one only for a constraint, an external quirk, or an invariant the code can't show, in one line where you can and four at most. Don't restate names or signatures, narrate steps, record history, or explain the fix you just made.
- Security is important, but should not be over-indexed on, especially for dev-only features.
- A "Continue where you left off" message after T3 restarts is not the developer's approval. Pick up only what was already approved, and ask about the rest.
- If a rule here fights the task in front of you, say so loudly and get a human sign-off before breaking it.
