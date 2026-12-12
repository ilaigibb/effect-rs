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
crate as a package, by its name with the part before the first `-` as the
scope: `modrinth-content-management` is `@modrinth/content-management`, and a
name without a `-` is itself. The crate needs no change. Every public type with
`#[derive(Schema)]` is in the package, as the schema Effect's own `Codegen`
writes for it: checks, optional keys and the rest of what the derive reads. The
root exports every type, each public module is a subpath
(`@acme/presence/status`), and named, namespace, default and `import type`
imports work as for any package.

`rsfx-codegen rust`, from `@rsfx/codegen`, writes the packages a TypeScript
project imports, into `.rsfx/`, linked from `node_modules`. Nothing is
committed. Run it before tsc, tests or a build
(`"check": "rsfx-codegen rust && tsc -p ."`), and `rsfx-codegen rust --watch`
beside the dev server. It builds a small program per crate the first time,
then again only when the crate's Rust changes. A generic type gets no schema,
and a name two modules share is left out of the root; generating says so. The
crate must build before its package exists, so it cannot `import!` a contract
that imports it back: keep the types such a contract holds in a crate of their
own.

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
derive, `Ord` too as a record's key, and a public path, which a `pub use` of a
private module's type gives.

A group used only between Rust programs can be written in Rust with
`#[rpc(...)]` on each payload type and `rpc_group!`; see the
[conformance contract](./packages/effect/core/examples/rpc_conformance/contract.rs).
