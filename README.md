# rsfx

The bridge between Rust and TypeScript Effect: a TypeScript Effect app calls a Rust service like any other Effect service, Rust calls TypeScript the same way, and both share one set of contracts, written once in TypeScript.

```sh
cargo add rsfx
pnpm add -D @rsfx/codegen --allow-build=esbuild
```

```rust
use rsfx::import;

import!({ TodoRpcs, Todo } from "@acme/contracts");

let server = rsfx::rpc::RpcServer::builder::<TodoRpcs>()
    .handle(|todo_rpcs::GetTodo { id }, _| async move { Ok(Todo { id, title: "Ship rsfx".into() }) })
    .build()?;
```

`Todo` and `TodoRpcs` are generated from the TypeScript schema and RPC group, so changing the contract fails every Rust use of it at compile time.

- [Install rsfx](docs/user/install.md): requirements, features, and what each build error means.
- [LLMS.md](LLMS.md): writing code with rsfx, for agents and for people.
- [All docs](docs/README.md), including how rsfx works inside.

Licensed under either of [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.
