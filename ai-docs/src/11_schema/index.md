## Rust types with Effect's rules

`#[derive(Schema)]` gives a Rust type the schema Effect would write for it, read
from serde's attributes, for data that never leaves Rust but should follow
Effect's rules: a settings file, a database row, a message on disk. Imported
types already have it.

`#[schema(...)]` adds what serde cannot say: `check(...)` with Effect's check
names in snake case, `safe_int`, `optional_key`, and `as = OtherType` for a
field serde writes with `with`. An attribute the derive cannot describe, such as
`deny_unknown_fields`, fails at compile time. `rsfx::schema::DateTimeUtc` and
`uuid::Uuid` need no attribute: they are `Schema.DateTimeUtc` and
`Schema.String.check(Schema.isUUID())`.

A contract's home is TypeScript unless a Rust crate must own the type, such as
a crate kept close to an upstream that changes it. TypeScript then imports the
Rust type. One test in that crate lists the types, and
`rsfx::testing::typescript` writes their schemas to a TypeScript file through
Effect's own `Codegen`: checks, optional keys and the rest of what the derive
reads. A contract imports and re-exports that file like any other module. Turn
on rsfx's `typescript` feature in `[dev-dependencies]`.

Commit the file. When it is missing or no longer matches the Rust types, the
test writes the new one and fails, so CI fails on a stale copy and the next
local run passes. Run `cargo test --no-fail-fast` to update it: another test
that reads the stale copy may fail first. Keep the file out of your formatter: the test compares it
byte for byte.

Rust that imports a contract holding such a type uses the Rust type itself,
never a copy: `import!({ UserStatus } from ...)` is the crate's own
`UserStatus`, and a generated struct or RPC that holds one holds that type.
The code generated for such a contract lives, hidden, in the lowest crate that
imports it and depends on the crates of the types it holds. Other crates that
import it must depend on that crate; `import!` says so when they do not. That
crate's root file (`src/lib.rs` or `src/main.rs`) needs an `import!` at the top
level, outside any `mod` and without `#[cfg]`, which brings the hidden code,
and that crate must depend on the types' crates on every target and feature.
When two crates that
import a contract do not depend on each other, import it in a crate both depend
on. The type needs `Clone`, `Debug` and `PartialEq`, which generated types
derive, `Ord` too as a record's key, and a public module path.

A group used only between Rust programs can be written in Rust with
`#[rpc(...)]` on each payload type and `rpc_group!`; see the
[conformance contract](./packages/effect/core/examples/rpc_conformance/contract.rs).
