## Installing rsfx

rsfx ships as halves that always share one version, the way Tauri does: the
`rs-effx` crate for Rust, and on npm `@rsfx/codegen` (the codegen `import!`
runs) and `@rsfx/vitest` (tests). Tauri apps add the `rsfx-platform-tauri` crate
and `@rsfx/platform-tauri`.

`rs-effx` is only the name in `Cargo.toml`. In code the crate is `rsfx`, as in
`use rsfx::import;`. The crate called `rsfx` on crates.io is another project.

You need Rust 1.95 or newer, Node 22.18 or newer on `PATH` when cargo builds,
and a JavaScript workspace (pnpm, npm, yarn or bun) that holds your TypeScript
contracts. Until the first release, [install from git](#using-rsfx-from-git).

```sh
# In the crate that imports contracts.
cargo add rs-effx --features websocket
# At the root of the JavaScript workspace. `effect` is its peer, at `~4.2.2`.
pnpm add -D @rsfx/codegen --allow-build=esbuild
```

The default features import contracts and serve or call their RPC groups over
any byte stream. Each other feature adds one of Effect's subpaths as a module,
or a transport:

| Feature      | Brings                                                          |
| ------------ | --------------------------------------------------------------- |
| `import`     | `rsfx::import!`, `rsfx::rpc` and `#[derive(Schema)]`. Default.  |
| `socket`     | `rsfx::socket`, as `effect/socket`.                             |
| `http`       | `rsfx::http`, as `effect/http`, and RPC over HTTP.              |
| `websocket`  | Websockets, and RPC over them.                                  |
| `tls`        | `https://` clients with `http`, and `wss://` with `websocket`.  |
| `http-api`   | `rsfx::http_api`, as `effect/http-api`.                         |
| `process`    | `rsfx::process`, as `effect/process`: child processes.          |
| `sql`        | `rsfx::sql`, as `effect/sql`, on sqlx.                          |
| `sql-sqlite` | `rsfx::sql_sqlite`, as `@effect/sql-sqlite-node`.               |
| `testing`    | A TypeScript test drives the program, through `@rsfx/vitest`.   |
| `roundtrip`  | `rsfx::testing::roundtrip`, for a test. Turn it on in dev-deps. |

The first build runs Node to load the contracts. Later builds run it only when a
TypeScript file it read changes. When the build stops, it says why:

| Error                                                                                       | What to do                                                            |
| ------------------------------------------------------------------------------------------- | --------------------------------------------------------------------- |
| `` `@acme/shared` is new to rsfx, which generates it on the next build. Fix: build again `` | The first import of a package after a build. Build again.             |
| `the crate rs-effx is 0.2.0 but the npm package @rsfx/codegen is 0.1.0. Fix: ...`           | The two halves must be the same version. Run the command it names.    |
| `cannot find the npm package @rsfx/codegen`                                                 | Run the command it names at the root of the JavaScript workspace.     |
| `cannot run node`                                                                           | Install Node 22.18 or newer. The next build retries.                  |
| `cannot find the package`                                                                   | Check the name, or install the package. The install reruns the build. |
| ``cannot find macro `import` in this scope``                                                | Add `use rsfx::import;` to the file.                                  |
