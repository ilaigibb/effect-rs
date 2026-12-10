## Rust types with Effect's rules

`#[derive(Schema)]` gives a Rust type the schema Effect would write for it, read
from serde's attributes, for data that never leaves Rust but should follow
Effect's rules: a settings file, a database row, a message on disk. Imported
types already have it.

`#[schema(...)]` adds what serde cannot say: `check(...)` with Effect's check
names in snake case, `safe_int`, `optional_key`, and `as = OtherType` for a
field serde writes with `with`. An attribute the derive cannot describe, such as
`deny_unknown_fields`, fails at compile time.

TypeScript cannot import a Rust type yet, so a contract that crosses the bridge
is written in TypeScript. A group used only between Rust programs can be written
in Rust with `#[rpc(...)]` on each payload type and `rpc_group!`; see the
[conformance contract](./packages/effect/core/examples/rpc_conformance/contract.rs).
