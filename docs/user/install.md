# Install rsfx

rsfx ships as two packages that always share one version, the way Tauri does:

- the `rsfx` crate on crates.io, for Rust;
- the `rsfx` package on npm, for TypeScript. It holds the codegen that `import!` runs, and `rsfx/testing`, which runs your Rust program in a TypeScript test.

## Requirements

- Rust 1.95 or newer, the version rsfx is tested with.
- Node 22.18 or newer, on `PATH` when cargo builds.
- A JavaScript workspace (pnpm, npm, yarn or bun) that holds your TypeScript contracts.

## Install

In the crate that imports contracts:

```sh
cargo add rsfx
```

At the root of the JavaScript workspace:

```sh
pnpm add -D rsfx --allow-build=esbuild
```

`--allow-build=esbuild` approves the install script of esbuild, which the codegen uses; with npm, yarn or bun, add `rsfx` as a dev dependency the usual way.

`effect` is a peer dependency of `rsfx`: install it beside `rsfx`, at the version `rsfx` names (`effect@~4.2.0`).

The default features import contracts and serve or call their RPC groups over any byte stream, such as a QUIC stream. Other features add Effect's subpaths as modules, and transports:

| Feature      | Brings                                                         |
| ------------ | -------------------------------------------------------------- |
| `import`     | `rsfx::import!`, `rsfx::rpc` and `#[derive(Schema)]`. Default. |
| `socket`     | `rsfx::socket`.                                                |
| `http`       | `rsfx::http`, and RPC over HTTP.                               |
| `websocket`  | `rsfx::socket` websockets, and RPC over them.                  |
| `tls`        | `https://` clients with `http`, and `wss://` with `websocket`. |
| `http-api`   | `rsfx::http_api`.                                              |
| `sql`        | `rsfx::sql`, Effect's `effect/sql` on sqlx.                    |
| `sql-sqlite` | `rsfx::sql_sqlite`, [SQLite](./sql.md) for `rsfx::sql`.        |
| `testing`    | A [TypeScript test](./testing.md) drives the program.          |
| `arbitrary`  | `rsfx::arbitrary`, random values of contract types.            |
| `roundtrip`  | `rsfx::testing::roundtrip`, for a test.                        |

```sh
cargo add rsfx --features websocket
```

## Import a contract

```rust
use rsfx::import;

import!({ TodoRpcs, Todo, TodoNotFound } from "@acme/contracts");
```

Nothing lists your packages. rsfx reads the `import!` calls in your cargo workspace and finds each package the way Node would from the importing crate: linked in a `node_modules` folder above it, or a package of your JavaScript workspace (`pnpm-workspace.yaml`, or `workspaces` in package.json). The package's `exports` decide what each specifier means, so `@acme/contracts/todos` is its `./todos` export.

The first build runs Node to load the contracts. Later builds run it only when a TypeScript file it read changes. The generated Rust is readable under `target/rsfx/`.

## When the build says

| Error                                                                                       | What to do                                                            |
| ------------------------------------------------------------------------------------------- | --------------------------------------------------------------------- |
| `` `@acme/shared` is new to rsfx, which generates it on the next build. Fix: build again `` | The first import of a package after a build. Build again.             |
| `rsfx crate is 0.2.0 but the npm package rsfx is 0.1.0. Fix: pnpm add -D rsfx@0.2.0`        | The two halves must be the same version. Run the command it names.    |
| `cannot find the npm package rsfx`                                                          | Run the command it names at the root of the JavaScript workspace.     |
| `cannot run node`                                                                           | Install Node 22.18 or newer. The next build retries.                  |
| `cannot find the package`                                                                   | Check the name, or install the package. The install reruns the build. |
| ``cannot find macro `import` in this scope``                                                | Add `use rsfx::import;` to the file.                                  |

## Before the first release

Until rsfx is on crates.io and npm, install both halves from git:

```sh
cargo add --git https://github.com/ilaigibb/rsfx rsfx
pnpm add -D "rsfx@github:ilaigibb/rsfx#path:/packages/rsfx" --allow-build=esbuild
```

pnpm also refuses to run the git package's own build until you approve it. Its error names the exact `allowBuilds` line to add to `pnpm-workspace.yaml`; add it and install again.
