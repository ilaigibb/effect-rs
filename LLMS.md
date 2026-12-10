# rsfx documentation

rsfx is the bridge between Rust and TypeScript Effect. A TypeScript Effect app
calls a Rust service like any other Effect service, Rust calls TypeScript the
same way, and both share one set of contracts, written once in TypeScript.

This documentation covers only what rsfx adds. For writing Effect code itself
(`Effect.gen`, `Schema`, services, errors, streams, RPC groups), read Effect's
[`LLMS.md`](https://github.com/Effect-TS/effect/blob/effect%404.2.0/LLMS.md). Everything
it says about the TypeScript side holds unchanged when the other side is Rust.

**Note**: The examples in this documentation contain comments for illustration
purposes. In practice, you would not include these comments in your code.

## Installing rsfx

Add the `rsfx` crate to Rust, and `@rsfx/codegen` to the JavaScript workspace
that holds your contracts, at the same version. The default features import
contracts and serve or call them over any byte stream. Add `websocket` and
`http` for those transports.

```sh
cargo add rsfx --features websocket
pnpm add -D @rsfx/codegen --allow-build=esbuild
```

- **[Install rsfx](./docs/user/install.md)**: every feature, and what each build
  error means and how to fix it.
- **[Use rsfx from git](./docs/user/from-git.md)**: until the first release.

## Importing TypeScript contracts

A contract is an Effect `Schema` or `RpcGroup`, written in TypeScript as Effect's
`LLMS.md` teaches. Rust imports it with `import!`. Never write the Rust copy by
hand: when the contract changes, every Rust use of it fails at compile time.

```ts
// packages/contracts/src/todos.ts, in the "@acme/contracts" package
import { Schema } from "effect";
import { Rpc, RpcGroup } from "effect/rpc";

export class Todo extends Schema.Class<Todo>("Todo")({
  id: Schema.String,
  title: Schema.String.check(Schema.isMinLength(1)),
  done: Schema.Boolean,
}) {}

export class TodoNotFound extends Schema.TaggedError<TodoNotFound>()("TodoNotFound", {
  id: Schema.String,
}) {}

export const TodoRpcs = RpcGroup.make(
  Rpc.make("GetTodo", { payload: { id: Schema.String }, success: Todo, error: TodoNotFound }),
  Rpc.make("AddTodo", { payload: { title: Schema.String }, success: Todo }),
  Rpc.make("WatchTodos", { success: Schema.Array(Todo), stream: true }),
);
```

```rust
use rsfx::import;

// The specifier is the package's export, as a TypeScript import would name it.
import!({ TodoRpcs, Todo, TodoNotFound } from "@acme/contracts/todos");

// A group brings a module, named after it, with one payload type per RPC.
use todo_rpcs::*;
```

Imported types are plain Rust: `Todo` is a struct with `id`, `title` and `done`,
`TodoNotFound` a struct with `id`. They keep the schema's checks, so decoding a
`Todo` with an empty title fails with Effect's own message.

The package is found the way Node finds it from the importing crate, and the
generated Rust is readable under `target/rsfx/`. Nothing lists the packages.

Something Rust cannot run (a JavaScript filter, a function, a schema built on
one) still imports. It fails where you use it, with the reason and the fix.

## Serving an RPC group from Rust

Use `RpcServer::builder` with one handler per RPC. A handler takes the payload
and an `RpcContext`, and returns the success or the RPC's typed error. `build`
fails if an RPC has no handler.

```rust
use rsfx::rpc::{RpcSerialization, RpcServer};
use rsfx::http::http::Method;
use rsfx::http::{HttpRouter, HttpServer};
use rsfx::{SubscriptionRef, import};
use futures_util::StreamExt;

import!({ TodoRpcs, Todo, TodoNotFound } from "@acme/contracts/todos");

use todo_rpcs::*;

fn server(todos: SubscriptionRef<Vec<Todo>>) -> RpcServer {
    RpcServer::builder::<TodoRpcs>()
        .handle({
            let todos = todos.clone();
            move |GetTodo { id }, _| {
                let found = todos.get().into_iter().find(|todo| todo.id == id);
                // The typed error reaches the Effect caller as its `TodoNotFound`.
                async move { found.ok_or(TodoNotFound { id }) }
            }
        })
        .handle({
            let todos = todos.clone();
            move |AddTodo { title }, _| {
                let todo = Todo { id: title.clone(), title, done: false };
                todos.update(|list| list.push(todo.clone()));
                async move { Ok(todo) }
            }
        })
        // A live list: the list now, then the list after every change.
        .handle_stream(move |_: WatchTodos, _| todos.changes().map(Ok))
        .build()
        .expect("every RPC has a handler")
}

#[tokio::main]
async fn main() -> std::io::Result<()> {
    let server = server(SubscriptionRef::new(Vec::new()));
    let router = HttpRouter::new()
        .add(Method::GET, "/rpc", server.websocket_handler(RpcSerialization::Json))
        .expect("a valid route");
    tokio::select! {
        served = HttpServer::bind("127.0.0.1:3000").await?.serve(router) => served?,
        () = rsfx::shutdown_signal() => {}
    }
    // Waits for running handlers, as Effect's server does when its scope closes.
    server.shutdown().await;
    Ok(())
}
```

An RPC whose error is a union, or that has middleware with errors of its own,
gets an enum named after it (`GetTodoError`) with a `From` impl for each error,
so `?` works on the shared error types. Middleware errors join it as they join
Effect's `Rpc.exitSchema`.

Serve over HTTP with `server.http_handler(serialization)` on a `POST` route,
and over any byte stream, such as a QUIC stream, with
`rsfx::rpc::serve_socket`.

### Cancel and cleanup

When the Effect caller interrupts a call, rsfx drops the handler's future or
stream, so Rust's `Drop` runs as Effect's finalizers do. To run async cleanup
that the interrupt waits for, as `Effect.ensuring` does, use `rsfx::ensuring`.

```rust
use rsfx::ensuring;

.handle(|AddTodo { title }, _| {
    ensuring(save(title), async { release_lock().await })
})
```

Start background work with `rsfx::Fiber::spawn`, not `tokio::spawn`: a fiber is
interrupted with its parent and waits for its cleanup, and tests can see it.

### Tracing

Each call runs in a `tracing` span, `rpc.server`, that carries the Effect
caller's trace and span ids, so spans you open in a handler nest under it. An
`RpcClient` call made inside a handler continues the caller's trace, as a call
inside an Effect handler does.

## Calling Rust from Effect

The Effect side does not change: a Rust server is an Effect RPC server. Build
the client exactly as Effect's `LLMS.md` shows, with any protocol the Rust side
serves.

```ts
import { Effect, Layer } from "effect";
import { RpcClient, RpcSerialization } from "effect/rpc";
import { Socket } from "effect/socket";
import { TodoRpcs } from "@acme/contracts/todos";

const Protocol = RpcClient.layerProtocolSocket().pipe(
  Layer.provide(Socket.layerWebSocket("ws://127.0.0.1:3000/rpc")),
  Layer.provide(Socket.layerWebSocketConstructorGlobal),
  Layer.provide(RpcSerialization.layerJson),
);

Effect.gen(function* () {
  const client = yield* RpcClient.make(TodoRpcs);
  yield* client.AddTodo({ title: "Ship it" });
  // Fails with TodoNotFound, the same class a TypeScript server would send.
  yield* client.GetTodo({ id: "missing" });
}).pipe(Effect.scoped, Effect.provide(Protocol));
```

## Calling TypeScript from Rust

`RpcClient` calls any Effect RPC server, written in TypeScript or Rust. A call
returns the success, or an `RpcError` whose `Failure` is the RPC's typed error.

```rust
use futures_util::StreamExt;
use rsfx::rpc::{RpcClient, RpcError, RpcSerialization};

let client: RpcClient<TodoRpcs> =
    RpcClient::websocket("ws://127.0.0.1:3000/rpc", RpcSerialization::Json).await?;

match client.call(GetTodo { id: "missing".into() }).await {
    Ok(todo) => println!("{}", todo.title),
    Err(RpcError::Failure(TodoNotFound { id })) => println!("no todo {id}"),
    Err(other) => return Err(other.into()),
}

// Dropping the stream interrupts it on the server.
let mut lists = client.stream(WatchTodos);
while let Some(list) = lists.next().await {
    println!("{} todos", list?.len());
}
```

`call_with` and `stream_with` take `CallOptions`, for headers and a parent span.
`RpcClient::http` and `RpcClient::socket` connect over the other transports.

## Testing across both languages

`@rsfx/vitest` runs a Rust program inside an Effect test, the way
`@effect/vitest` runs Effect code. The program's clock follows the test's
`TestClock`, and `settle` waits until the program is idle. Build the program
with rsfx's `testing` feature, and sleep with `rsfx::clock`, not `tokio::time`.

```ts
import { NodeServices } from "@effect/platform-node";
import { assert, it } from "@effect/vitest";
import { RustProgram } from "@rsfx/vitest";
import { Effect } from "effect";
import { TodoRpcs } from "@acme/contracts/todos";

it.effect("adds a todo", () =>
  Effect.gen(function* () {
    const program = yield* RustProgram.make({ command: "target/debug/todos" });
    const client = yield* program.client(TodoRpcs);
    const todo = yield* client.AddTodo({ title: "Ship it" });
    assert.strictEqual(todo.title, "Ship it");
  }).pipe(Effect.provide(NodeServices.layer)),
);
```

`rsfx::testing::roundtrip()` checks that every imported contract means the same
in both languages: Effect's `Arbitrary` makes values, Rust decodes and encodes
them, and the test fails on the first that comes back different.

```rust
#[test]
fn contracts_round_trip() {
    rsfx::testing::roundtrip();
}
```

- **[Test a Rust program from TypeScript](./docs/user/testing.md)**: settling,
  driving the clock, and the lint that catches a sleep the test cannot drive.

## Working with SQL databases

`rsfx::sql` is `effect/sql` on sqlx. sqlx still checks queries at compile time;
rsfx makes each statement a span, rolls a cancelled transaction back before the
cancel completes, classifies errors as Effect does, and decodes rows through a
contract's schema.

```rust
use rsfx::sql::sql_schema;
use rsfx::sql_sqlite::sqlite_client::{self, SqliteClientConfig};

let sql = sqlite_client::make(SqliteClientConfig {
    filename: "app.db".into(),
    ..Default::default()
})
.await?;

// Fails on the first row that breaks the contract, with Effect's message.
let todos: Vec<Todo> = sql_schema::find_all(sqlx::query("SELECT * FROM todos"), &sql).await?;
```

- **[Databases with `rsfx::sql`](./docs/user/sql.md)**: transactions and
  migrations.

## Building Tauri apps

`rsfx-platform-tauri` makes a Tauri window an Effect platform, as
`@effect/platform-node` makes Node one. The Rust side serves the app's RPC group
over Tauri's IPC; the page provides `TauriServices.layer` and uses Effect's own
`FileSystem` and `HttpClient`, done in Rust. You write no Tauri command.

```rust
fn main() {
    tauri::Builder::default()
        .plugin(rsfx_platform_tauri::init(server(SubscriptionRef::new(Vec::new()))))
        .run(tauri::generate_context!())
        .expect("the app runs");
}
```

```ts
import { TauriServices } from "@rsfx/platform-tauri";

program.pipe(Effect.scoped, Effect.provide(TauriServices.layer), Effect.runFork);
```

- **[Build a Tauri app](./docs/user/tauri.md)**: the services, permissions, and
  running the same page in a dev browser tab.
- **[The sample app](./packages/platform/tauri/sample)**: all of it, working.

## More examples

These are tested against real Effect on every change:

- **[Serving and calling an imported group](./conformance/import/crates/todo-rpc/src/main.rs)**:
  middleware, every kind of error, streams, and both transports.
- **[A live list](./conformance/import/crates/live/src/main.rs)**: a
  `SubscriptionRef` streamed to an Effect UI `Subscription`.
- **[A program a test drives](./conformance/import/crates/ticker/src/main.rs)**:
  `rsfx::clock` and `Fiber::spawn` under a `TestClock`.
