# Importing TypeScript contracts

`import!({ Todo } from "@acme/contracts/todos")` gives Rust the TypeScript home's contract. The pieces: the [`import!` macro](../../crates/rsfx-macros/src/import.rs), the [`rsfx-ts` cache crate](../../crates/rsfx-ts/src/lib.rs) and its build logic in [`rsfx-build`](../../crates/rsfx-build/src/lib.rs), and the Node half in [`@rsfx/codegen import`](../../packages/codegen/src/import.ts).

## One crate holds every generated type

A proc macro cannot add a dependency, and two crates that each generated their own `Todo` could not pass it to each other. So every importer depends on the one `rsfx-ts` crate, whose build script generates all configured packages (`RSFX_CONTRACTS`), and `import!` expands to a `use` of it.

The proc macro stays thin: it only resolves the specifier and emits `::rsfx_ts::__import!(spec "<package>" "<subpath>" Name Alias)`. The cache crate generates `__import!` as a `macro_rules!` with one arm per export, so the knowledge of what exists, and every loud error, lives next to the generated code. The macro reads no cache file and needs no path to `target/`. Spans come from the user's tokens, so `compile_error!` points at the imported name.

## Cargo must not rebuild it

The build script prints `rerun-if-changed` for exactly the files Node read (contracts, their package.json files, `effect`'s package.json, the generator's sources). Unrelated Rust edits leave `rsfx-ts` Fresh. When cargo does rerun it, Node runs only if a file's hash changed (`target/rsfx/import.json`); the Rust emission always reruns because it is milliseconds and depends on the generator's own version. Files are written only when their content changed, so rustc's dep-info does not see new mtimes.

A rerun still recompiles `rsfx-ts` and its importers even when nothing changed: cargo treats any rerun of a build script as a change. Only a TypeScript edit causes one.

The build script never fails. A failure becomes the `__import!` fallback arm, so it shows up at each import line.

## One home per value

TypeScript re-exports freely (barrels), so Node loads every file the package's exports reach in one bundle, where a re-exported value is the same object. Each schema or constant gets one home, the file deepest in the import graph among those that export it; other files `pub use` it. Without this, `Todo` from `@acme/contracts` and from `@acme/contracts/todos` would be two Rust types.

Exported schemas become named references through `toRepresentations`'s `referencePolicy`, so a schema used inside another one points at its home's type (`codegen::generate_module`'s `external`). Effect keys references by the schema's encoded end: a transformation shares it with what it decodes from, and a bare `Schema.String` shares it with every string. Naming such a node after one export would rename every string in the package, so only exports that own their node are named.

The generator names a reference the first time it meets it. A root met first inside another root would get a suffixed name and an alias, so each file's roots are ordered dependencies first.

## What rustc decides

A bare `import!` without `#[macro_use] extern crate rsfx;` is rustc's own "cannot find macro" error, which no crate can reword. `rsfx check` reports it with the fix, and `rsfx init` adds the line.
