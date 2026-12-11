# Schemas across the bridge

## The document is the contract

A type crosses as Effect's own `SchemaRepresentation` document (the persistent JSON of `toJsonMultiDocument`), never as a format of ours. TypeScript produces it with `SchemaRepresentation.toRepresentations`, Rust produces it from `#[derive(Schema)]`, and each side generates its code from the other's document: Rust through [`rsfx::codegen`](../../packages/effect/core/src/codegen.rs), TypeScript through Effect's own `Codegen`. A document describes the encoded side, which is exactly what crosses the wire, so a `Schema.Class` arrives in Rust as a plain struct of its JSON form.

## Rust-home types reach TypeScript through a test

A Rust type's document comes from running its `Schema` impl, and Rust cannot list a crate's types, so some Rust code must name each one. A test in the crate that owns them does ([`rsfx::testing::typescript`](../../packages/effect/src/typescript.rs)): it is already built with the workspace's features, costs a normal build nothing, and runs where CI runs. The TypeScript is a committed file rather than one under `target/`, because tsc, Vite, Node and `import!`'s own contract loader all need it on disk before any cargo build, and a fresh checkout must typecheck. A stale file fails the test after it is rewritten, which keeps CI loud and the local fix one rerun away.

A TypeScript contract holding a Rust-home type, imported back into Rust, uses the home crate's type, not a copy. [`Export`](../../packages/effect/core/src/schema.rs) marks each exported type with its path (`rsfx/rust`, from `type_name`). The mark is an annotation, so it survives Effect's `Codegen` and `toRepresentations` whatever writes the TypeScript, and the generator turns any marked node into that type. Code that names the type cannot live in `rsfx`, which the home crate depends on, and a copy per importing crate would split the types merged groups share. So every item that names a crate's types, groups whose RPCs do included, lives in that crate. `#[derive(Schema)]` expands `rsfx::__home!(crate Type)` next to each type. The build script's arm for one type of the crate defines the module `__rsfx` there, with a `JsonCodec` through serde for each type it names. Every other arm is empty. `import!` names that module through `__home_dependency!`, which reads the importer's Cargo.toml, so a crate without the dependency gets the fix instead of rustc's unresolved path. The limits follow from this: an item that names two crates' types cannot cross, the type's module path must be public, generated types derive `Clone`, `Debug` and `PartialEq` of it, the home crate cannot import its own hosted items, and `testing::roundtrip` skips them.

## Rust holds values to Effect's rules, not serde's

serde alone cannot say what Effect says: excess keys are ignored and dropped, `null` is a valid value for an optional key, and checks (`isMinLength`, `isPattern`, ...) reject values that type fine. So [`schema::decode`](../../packages/effect/core/src/schema.rs) first runs the type's document over the JSON ([`parser.rs`](../../packages/effect/core/src/schema/parser.rs)) and hands serde what Effect decodes: excess keys dropped, decoding defaults and `catchDecoding` fallbacks in, bigints and dates in their canonical spelling. `schema::encode` runs the same check on what serde wrote, so Rust never sends a value Effect would reject. The derive reads serde's attributes so the document always describes what serde actually writes, and fails at compile time on attributes it cannot describe (`deny_unknown_fields`, `with` without `#[schema(as = ...)]`).

## Generated types are data plus small glue

Code generated from a TypeScript document does not use the derives. serde's derives and `#[derive(Schema)]` cost rustc most of the time and memory a contract crate takes to build, and a real app has thousands of these types. Instead each generated module embeds its schemas as one JSON string ([`Embedded`](../../packages/effect/core/src/schema/codec.rs)), and each type gets a non-generic [`JsonCodec`](../../packages/effect/core/src/schema/codec.rs) impl: read these keys, build this struct. serde and `Schema` reach that codec through one `generated!` invocation per module, and serde runs the embedded schema around it too, so `rsfx::rpc`, which decodes through serde, accepts and sends exactly what `schema::decode` and `schema::encode` do. The codec only reads the value the parser gives: it never applies a `catchDecoding` fallback or decoding default again, since a second pass sees the parser's output rather than the input and can choose differently. [`checks.test.ts`](../../packages/codegen/test/checks.test.ts) decodes each case through a generated type and serde to hold this. The embedded schema is the source document's own node, so checks need no Rust types of their own and the Rust type's document is the original by construction.

A generated type checks its own tag, so it cannot sit inside serde's internally tagged enum, which removes the tag before the member decodes. A tagged union whose member is a named type holds that type and picks it by tag in the generated codec instead.

An untagged union asks its embedded schema which member to decode ([`Parser::union_member`](../../packages/effect/core/src/schema/parser.rs)) instead of trying member codecs in order. Codecs skip checks, so two members that are both a Rust `String` differ only by a check, and Effect picks the first member whose checks pass. The schema sees the parser's output, though, so where a default or fallback reshaped the value, an earlier member may accept it than the one Effect matched: `Union([A, B])` with `B`'s default filling a key `A` requires decodes to `A`'s variant. The JSON is the same either way; only the variant differs.

The parser's errors are Effect's default formatter text, issue for issue: a caller that prints a Rust error sees what Effect would print. Union errors depend on Effect's candidate index, ported in [`ast.rs`](../../packages/effect/core/src/schema/ast.rs), and on the codec Effect builds with `toCodecJson`, which the document does not show (a `Number` accepts `"NaN"`, so its error lists those strings). [`differential.test.ts`](../../conformance/schema/differential.test.ts) checks acceptance, decoded values and error text against real Effect on random schemas. A difference it finds is fixed in Rust, or listed in its `known` table with the issue that tracks it.

Generic code here is instantiated once per type that uses it, in the user's crate. Keep generic functions on this path one call into non-generic work (no closures, iterator chains or `?` per field), and measure with `-Z dump-mono-stats` before adding to them.

`isPattern` and template literals run on `regress`, an ECMAScript regex engine, over UTF-16 ([`js_regex.rs`](../../packages/effect/core/src/schema/js_regex.rs)). A Rust regex dialect would match differently on `\s`, `.`, lookaround and `\p{...}`.

## Accepted gaps

Each is a place where Rust cannot or should not match Effect. The eval counts them separately instead of as failures.

- `Schema.Number` is `f64`, and serde writes a non-finite `f64` as `null`. Generated types read and write Effect's `"NaN"`/`"Infinity"` everywhere. Hand-written serde types need `rsfx::schema::number`, which covers `f64` inside `Option`, `Vec`, `Box`, maps and all-number tuples, but not tuples mixing numbers with other types or `optional(NullOr(Number))`.
- Rust `String` cannot hold a lone UTF-16 surrogate.
- `Schema.optional(T)` becomes `Option<T>` with the key skipped, so `{ a: undefined }` comes back as `{}`. Effect calls these different values.
- Dates are read as ISO 8601 only. Effect also accepts whatever `new Date(text)` guesses, in the sender's local time zone.
- Dates are chrono's, which holds the years -262143 to 262142; JavaScript's `Date` reaches ±275760. A date beyond fails to decode.
- Dates hold milliseconds, as Effect's do, so digits past the millisecond are dropped when a date is read.
- `uuid::Uuid` writes lowercase, so a UUID Effect sent in uppercase comes back lowercase.
