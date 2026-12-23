# Importing TypeScript contracts

`import!({ Todo } from "@acme/contracts/todos")` gives Rust the TypeScript home's contract. The pieces: the [`import!` macro](../../packages/effect/macros/src/import.rs), the [`rsfx` crate](../../packages/effect/src/lib.rs) that holds the generated code, its build logic in [`rsfx-build`](../../packages/codegen/src/lib.rs), and the Node half in [`rsfx-codegen import`](../../packages/codegen/src/import.ts).

## One crate holds every generated type

A proc macro cannot add a dependency, and two crates that each generated their own `Todo` could not pass it to each other. So every importer shares the `rsfx` crate, whose build script generates every imported package, and `import!` expands to a `use` of it.

Everything else lives in `rsfx-core`, which `rsfx` re-exports. A contract edit reruns the build script and recompiles `rsfx`, which is only re-exports and generated code, never the runtime. `rsfx-build` needs `rsfx-core`'s codegen at build time, so `rsfx-core` could not hold the generated code without depending on itself.

The proc macro stays thin: it only splits the specifier and emits `::rsfx::__import!(spec "<package>" "<subpath>" Name Alias "<request>")`. The build script generates `__import!` as a `macro_rules!` with one arm per export, so the knowledge of what exists, and every loud error, lives next to the generated code. The macro reads no cache file. The paths the generated arms hand it, such as `target/rsfx/requests` and a crate's root file, carry cargo's workspace root and the path from it. Cargo runs rustc from that root for every package under it, so the macro opens the path from the root there, and a target folder copied into another checkout, as a dev runner seeds one, opens that checkout's files. A package outside the root, or the root's own, runs from its own folder and opens the full path. Spans come from the user's tokens, so `compile_error!` points at the imported name.

## Which packages, with no config

Nothing lists the packages. The build script reads every `import!` in the cargo workspace's Rust files and resolves each package from its crate the way Node would: a `node_modules` link above it, else a package of the JavaScript workspace (`pnpm-workspace.yaml` or package.json `workspaces`). Cargo never tells a dependency's build script which workspace builds it, so the workspace is the nearest folder above the target folder with a `Cargo.toml`: the target folder may sit deeper than the root, as a dev runner's `target/dev` does.

The build script must not watch those Rust files: any edit would rerun it, and cargo rebuilds `rsfx` and every importer after any rerun. So an `import!` of a package the last run did not generate lands on `__import!`'s last arm, which calls `__import_request!`: it appends the crate's folder and the specifier to `target/rsfx/requests`, the one file the build script watches for this, and fails with "build again". The next build reruns, resolves it, and generates it. The same file covers a target folder outside the workspace, where the scan finds nothing. The build script creates it dated 1970, because cargo reruns a build script on every build while a watched file is missing.

A package that resolves nowhere gets an arm with the fix. While one is missing, the build script also watches the lockfiles and package.json files above the workspace, so the install that adds it reruns the build.

## Cargo must not rebuild it

The build script prints `rerun-if-changed` for exactly the files Node read (contracts, their package.json files, `effect`'s package.json, the generator's sources). Unrelated Rust edits leave `rsfx` Fresh. When cargo does rerun it, Node runs only if a file's hash changed (`target/rsfx/import.json`); the Rust emission always reruns because it is milliseconds and depends on the generator's own version. Files are written only when their content changed, so rustc's dep-info does not see new mtimes.

A rerun still recompiles `rsfx` and its importers even when nothing changed: cargo treats any rerun of a build script as a change. Only a TypeScript edit causes one.

The build script never fails. A failure becomes the `__import!` fallback arm, so it shows up at each import line.

## One home per value

TypeScript re-exports freely (barrels), so Node loads every file the package's exports reach in one bundle, where a re-exported value is the same object. Each schema or constant gets one home, the file deepest in the import graph among those that export it; other files `pub use` it. Without this, `Todo` from `@acme/contracts` and from `@acme/contracts/todos` would be two Rust types.

Exported schemas become named references through `toRepresentations`'s `referencePolicy`, so a schema used inside another one points at its home's type (`codegen::generate_module`'s `external`). Effect keys references by the schema's encoded end: a transformation shares it with what it decodes from, and a bare `Schema.String` shares it with every string. Naming such a node after one export would rename every string in the package, so only exports that own their node are named.

The generator names a reference the first time it meets it. A root met first inside another root would get a suffixed name and an alias, so each file's roots are ordered dependencies first.

## RPC groups

An imported `RpcGroup` is the same `rpc_group!` a Rust home writes, so one server and one client serve both. Group `TodoRpcs` also brings a module `todo_rpcs` with one payload type per RPC, because in rsfx an RPC _is_ its payload type and its `impl Rpc` names one tag. That is why a payload schema shared by several RPCs (t3code shares `PullRequestRef` thirteen times) becomes a newtype per RPC rather than the shared type itself.

`merge` keeps Effect's `Rpc` objects, and `.middleware` copies them with only the middleware list changed, so the Node half keys an RPC by its tag and the identity of its four schemas. Each RPC is defined once, in the module of the smallest group that holds it, and every other group's module re-exports it. A group that names no Rust type comes first: `rsfx` holds it, and a crate that holds generated code ([schema](schema.md#rust-home-types-reach-typescript-through-a-test)) can name `rsfx` but not the reverse. One engine handler then serves every host group that merges the engine's group, which `Includes` states and `RpcServerBuilder::include` uses.

An RPC's `Error` is what its handler returns: the RPC's error and its stream's error. Middleware differs per group, so it lives on membership: `Member<G>::Failure` is every failure the `Exit` can carry in G, as Effect's `Rpc.exitSchema` builds it, and clients decode that. A Rust server erases middleware errors to JSON, so handlers never need them. Each `RpcMiddleware.Service` imports as a key type whose `Error` is its error, `provide::<K>` takes only an implementation with that error, and each RPC carries its keys in `RpcInfo`, so the server runs an implementation exactly where the contract lists its key and `build` catches one nothing provides. The Node half builds both unions and hands every payload, success and error to the one schema document unnamed. A named schema is its home's type, an inline struct or union is an item, and anything else is its plain Rust type (`Vec<Todo>`), so handlers return what Effect handlers return. The exception is a value holding a check or a `Schema.Number`: a plain Rust type would skip the check, and plain serde sends `NaN` as `null` where Effect sends `"NaN"`, so it keeps a generated newtype, which carries both. A union of named errors is an enum over those types with a `From` for each, so a handler's `?` works on the shared `TodoNotFound`.

## What Rust cannot make fails where it is used

Something Rust cannot make (a JavaScript filter, a function, a client-side middleware, a schema that uses one of those) never blocks anything else. Its import succeeds, and the name is a placeholder that fails with the reason and the fix at the line that uses it. Only a typo fails at the import line: a package, subpath or name that does not exist.

A placeholder is `pub struct Name(pub ()) where for<'a> &'a (): NameCannotCross;`, with the reason in the trait's `#[diagnostic::on_unimplemented]`. A bound that names no generic is checked where the struct is defined, so a plain `(): NameCannotCross` would fail the `rsfx` crate. A higher-ranked one is checked only where the type is used, as a type, a value, a constructor or a pattern alike. A type alias to an unimplemented associated type looks simpler, but rustc rejects an alias in a tuple-struct pattern, which is how handlers take their payload, before it reads our message.

A group always imports. An RPC Rust cannot make is a placeholder in the group's module, so a handler or call for it fails where it is written, and the group's `rpc_group!` lists it as `unusable`. Clients call the rest. A server's `build()` fails while the list is not empty, naming each RPC and why, because Effect's callers would otherwise meet a missing RPC at runtime. Two RPCs whose tags need one Rust type are both unusable and share one placeholder, whose message names both tags.

## What rustc decides

A bare `import!` without `use rsfx::import;` is rustc's own "cannot find macro" error, which no crate can reword. rust-analyzer offers the `use` as a quick fix. `#[macro_use] extern crate rsfx;` at the crate root also works.
