## Importing TypeScript contracts

A contract is an Effect `Schema` or `RpcGroup`, written once in TypeScript as
Effect's LLMS.md teaches in
[Defining schemas](https://github.com/Effect-TS/effect/blob/effect%404.2.2/LLMS.md#defining-schemas-and-domain-models).
Rust imports it with `import!`. Never write the Rust copy by hand: when the
contract changes, every Rust use of it fails at compile time.

Nothing lists the packages. rsfx reads the `import!` calls in the cargo
workspace and finds each package the way Node would from the importing crate:
linked in a `node_modules` folder above it, or a package of the JavaScript
workspace. The package's `exports` decide what a specifier means, and a relative
path to a `.ts` file works too. The generated Rust is readable under
`target/rsfx/`.

What Rust cannot run (a JavaScript filter, a function, a schema built on one)
still imports. It fails where you use it, with the reason and the fix. An RPC
group with such an RPC imports too: clients call the rest, and a server's
`build` names what it cannot serve.

Dates and UUIDs come as the types Rust code already uses: `Schema.DateTimeUtc`
is `rsfx::schema::DateTimeUtc`, chrono's `DateTime<Utc>` wrapped so its serde
writes what Effect writes (`From` converts either way, and it derefs to chrono's),
and a string checked with `Schema.isUUID()` is `uuid::Uuid` (`rsfx::schema::Uuid`). A
`Schema.fromJsonString(X)` is `rsfx::schema::JsonString<X>`: the value, which
crosses as a string of its JSON.
