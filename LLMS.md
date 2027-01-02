# rsfx documentation

rsfx is the bridge between Rust and TypeScript Effect. A TypeScript Effect app
calls a Rust service like any other Effect service, Rust calls TypeScript the
same way, and both share one set of contracts, written once in TypeScript.

Use rsfx when one app has both languages: an Effect frontend or server with a
Rust core, a Tauri app, or a Rust program a TypeScript service drives. Rust
gets Effect's typed errors, streams, cancel, tracing and schema rules where they
cross; inside Rust you write plain `async` Rust with `Result` and `?`.

This documentation covers only what rsfx adds. For writing Effect code itself
(`Effect.gen`, `Schema`, services, errors, streams, RPC groups), read Effect's
[`LLMS.md`](https://github.com/Effect-TS/effect/blob/effect%404.2.2/LLMS.md).
Everything it says about the TypeScript side holds unchanged when the other side
is Rust.

**Note**: The examples in this documentation contain comments for illustration
purposes. In practice, you would not include these comments in your code.

## Installing rsfx

rsfx ships as halves that always share one version, the way Tauri does: the
`rs-effx` crate for Rust, and on npm `@rsfx/codegen` (the codegen `import!`
runs) and `@rsfx/vitest` (tests). Tauri apps add the `rsfx-platform-tauri` crate
and `@rsfx/platform-tauri`.

`rs-effx` is only the name in `Cargo.toml`. In code the crate is `rsfx`, as in
`use rsfx::import;`. The crate called `rsfx` on crates.io is another project.

You need Rust 1.95 or newer, Node 22.18 or newer on `PATH` when cargo builds,
and a JavaScript workspace (pnpm, npm, yarn or bun) that holds your TypeScript
contracts. Until the first release, [install from git](#using-rsfx-from-git).

```sh
# In the crate that imports contracts.
cargo add rs-effx --features websocket
# At the root of the JavaScript workspace. `effect` is its peer, at `~4.2.2`.
pnpm add -D @rsfx/codegen --allow-build=esbuild
```

The default features import contracts and serve or call their RPC groups over
any byte stream. Each other feature adds one of Effect's subpaths as a module,
or a transport:

| Feature      | Brings                                                          |
| ------------ | --------------------------------------------------------------- |
| `import`     | `rsfx::import!`, `rsfx::rpc` and `#[derive(Schema)]`. Default.  |
| `socket`     | `rsfx::socket`, as `effect/socket`.                             |
| `http`       | `rsfx::http`, as `effect/http`, and RPC over HTTP.              |
| `websocket`  | Websockets, and RPC over them.                                  |
| `tls`        | `https://` clients with `http`, and `wss://` with `websocket`.  |
| `http-api`   | `rsfx::http_api`, as `effect/http-api`.                         |
| `process`    | `rsfx::process`, as `effect/process`: child processes.          |
| `sql`        | `rsfx::sql`, as `effect/sql`, on sqlx.                          |
| `sql-sqlite` | `rsfx::sql_sqlite`, as `@effect/sql-sqlite-node`.               |
| `testing`    | A TypeScript test drives the program, through `@rsfx/vitest`.   |
| `roundtrip`  | `rsfx::testing::roundtrip`, for a test. Turn it on in dev-deps. |

The first build runs Node to load the contracts. Later builds run it only when a
TypeScript file it read changes. When the build stops, it says why:

| Error                                                                                       | What to do                                                            |
| ------------------------------------------------------------------------------------------- | --------------------------------------------------------------------- |
| `` `@acme/shared` is new to rsfx, which generates it on the next build. Fix: build again `` | The first import of a package after a build. Build again.             |
| `the crate rs-effx is 0.2.0 but the npm package @rsfx/codegen is 0.1.0. Fix: ...`           | The two halves must be the same version. Run the command it names.    |
| `cannot find the npm package @rsfx/codegen`                                                 | Run the command it names at the root of the JavaScript workspace.     |
| `cannot run node`                                                                           | Install Node 22.18 or newer. The next build retries.                  |
| `cannot find the package`                                                                   | Check the name, or install the package. The install reruns the build. |
| ``cannot find macro `import` in this scope``                                                | Add `use rsfx::import;` to the file.                                  |

## Using rsfx from git

Until rsfx is on crates.io and npm, take every half from GitHub, on the same
commit. Commits between two releases share a version, so the version check
cannot catch a mismatch.

```sh
cargo add --git https://github.com/ilaigibb/effect-rs rs-effx
pnpm add -D "@rsfx/codegen@github:ilaigibb/effect-rs#path:/packages/codegen" --allow-build=esbuild
# The same way for the others: path:/packages/vitest, path:/packages/platform/tauri.
pnpm add -D "@rsfx/vitest@github:ilaigibb/effect-rs#path:/packages/vitest"
```

pnpm builds a package it installs from git, and stops until you allow that. Its
error names an `allowBuilds` key that ends in the commit. Add it to
`pnpm-workspace.yaml` and install again:

```yaml
allowBuilds:
  "@rsfx/codegen@https://codeload.github.com/ilaigibb/effect-rs/tar.gz/<commit>#path:/packages/codegen": true
```

To try a branch, name it on both sides: `branch = "my-branch"` in Cargo, and
`#my-branch&path:/packages/codegen` in pnpm. For a fixed commit, use
`rev = "<commit>"` and `#<commit>&path:/packages/codegen`.

`Cargo.lock` and `pnpm-lock.yaml` each pin a commit, so a build never moves on
its own. Update both together with `cargo update -p rs-effx` and
`pnpm update @rsfx/codegen`; pnpm's error then names the new `allowBuilds` key.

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

### Writing a contract in TypeScript

A contract is plain Effect: a `Schema` or an `RpcGroup`, exported from a package. Nothing in it
is specific to rsfx. This one is the `./todos` export of the `@acme/contracts` package, and
the examples below import it.

```ts
import { Schema } from "effect";
import { Rpc, RpcGroup } from "effect/rpc";

export class Todo extends Schema.Class<Todo>("Todo")({
  id: Schema.String,
  // Checks cross too: Rust rejects an empty title with Effect's own message.
  title: Schema.String.check(Schema.isMinLength(1), Schema.isMaxLength(120)),
  done: Schema.Boolean,
}) {}

export class TodoNotFound extends Schema.TaggedError<TodoNotFound>()("TodoNotFound", {
  id: Schema.String,
}) {}

export class TodoLocked extends Schema.TaggedError<TodoLocked>()("TodoLocked", {
  id: Schema.String,
  by: Schema.String,
}) {}

export const TodoRpcs = RpcGroup.make(
  Rpc.make("GetTodo", { payload: { id: Schema.String }, success: Todo, error: TodoNotFound }),
  Rpc.make("AddTodo", { payload: { title: Schema.String }, success: Todo }),
  // A union error: Rust gets an enum, `CompleteTodoError`, with a variant for each.
  Rpc.make("CompleteTodo", {
    payload: { id: Schema.String },
    success: Todo,
    error: Schema.Union([TodoNotFound, TodoLocked]),
  }),
  // A stream: the list now, then the list after every change.
  Rpc.make("WatchTodos", { success: Schema.Array(Todo), stream: true }),
);
```

### Importing a contract into Rust

`import!` names the package export as a TypeScript import would. The types it brings are plain
Rust, and they hold values to Effect's rules, not serde's.

```rust
use rsfx::rpc::RpcGroup;
use rsfx::{import, schema};
use serde_json::json;

import!({ Todo, TodoRpcs } from "@acme/contracts/todos");

// A group brings a module named after it, with one payload type per RPC.
use todo_rpcs::{AddTodo, GetTodo};

fn main() {
    // `Todo` is a struct with the schema's fields, in Rust's case. When the TypeScript `Todo`
    // changes, this literal stops compiling: the type checker is the drift check.
    let todo = Todo {
        id: "1".into(),
        title: "Ship it".into(),
        done: false,
    };

    // An RPC is its payload type.
    let _get = GetTodo {
        id: todo.id.clone(),
    };
    let _add = AddTodo {
        title: todo.title.clone(),
    };

    // `schema::decode` runs the contract's checks, so an empty title fails with the text
    // Effect would print.
    let error = schema::decode::<Todo>(json!({ "id": "2", "title": "", "done": false }))
        .expect_err("the title is too short");
    println!("{error}");

    // The group lists its RPCs by tag, as Effect's `RpcGroup` does.
    for rpc in TodoRpcs::RPCS {
        println!("{}", rpc.tag);
    }
}
```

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

### Decoding a settings file through a derived schema

`#[derive(Schema)]` next to serde's derives gives a Rust type the schema Effect would write
for it, read from serde's attributes. `schema::decode` then holds JSON to Effect's rules:
checks run, unknown keys are dropped, and errors read as Effect's.

```rust
use rsfx::schema::{self, Schema};
use serde::{Deserialize, Serialize};
use serde_json::json;

/// A setting the app reads from a file a user can edit, so it is checked as Effect checks.
#[derive(Debug, Schema, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SyncSettings {
    // `Schema.String.check(Schema.isMinLength(1), Schema.isMaxLength(64))`
    #[schema(check(is_min_length(1), is_max_length(64)))]
    device_name: String,
    // `i64` crosses as a string unless marked safe: `Schema.Int` with a safe-integer check.
    #[schema(safe_int)]
    interval_seconds: i64,
    // `Schema.optionalKey(Schema.String)`: the key may be missing, but not `null`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(optional_key)]
    proxy: Option<String>,
    mode: SyncMode,
}

/// A union of string literals: `Schema.Literals(["manual", "automatic"])`.
#[derive(Debug, Schema, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum SyncMode {
    Manual,
    Automatic,
}

/// A tagged error, as `Schema.TaggedError` encodes one.
#[derive(Debug, Schema, Serialize, Deserialize)]
#[serde(tag = "_tag")]
struct SettingsInvalid {
    message: String,
}

fn load(text: &str) -> Result<SyncSettings, SettingsInvalid> {
    schema::decode_str(text).map_err(|error| SettingsInvalid {
        message: error.to_string(),
    })
}

fn main() {
    let settings = load(r#"{ "deviceName": "laptop", "intervalSeconds": 60, "mode": "manual" }"#);
    println!("{settings:?}");

    // Fails as Effect fails: `Expected a value with a length of at least 1 at ["deviceName"]`.
    let empty = json!({ "deviceName": "", "intervalSeconds": 60, "mode": "manual" });
    println!("{:?}", load(&empty.to_string()));

    // The schema document, as Effect's `SchemaRepresentation` writes it.
    println!(
        "{}",
        schema::Export::new()
            .schema::<SyncSettings>("SyncSettings")
            .to_json()
    );
}
```

### A Rust crate TypeScript imports

Nothing marks the crate for TypeScript: every public type with `#[derive(Schema)]` is in its
package, `acme-presence` as `@acme/presence`, and each public module is a subpath.

```rust
use rsfx::schema::{DateTimeUtc, Schema};
use serde::{Deserialize, Serialize};

#[derive(Schema, Serialize, Deserialize)]
#[serde(transparent)]
#[schema(check(is_pattern("^[0-9A-Za-z]{8}$")))]
pub struct UserId(pub String);

#[derive(Schema, Serialize, Deserialize)]
pub struct UserStatus {
    pub user_id: UserId,
    // `Schema.NullOr(Schema.String)`, as serde writes `None`.
    pub profile_name: Option<String>,
    pub last_update: DateTimeUtc,
}
```

### Importing the crate into a contract

The crate is a package of plain Effect schemas, so a contract imports and re-exports them like
any other. `rsfx-codegen rust` writes it before tsc runs; `--watch` keeps it current in dev.

```ts
import { Schema } from "effect";
import { Rpc, RpcGroup } from "effect/rpc";
import { UserStatus } from "@acme/presence";

export { UserId, UserStatus } from "@acme/presence";

export const FriendRpcs = RpcGroup.make(
  Rpc.make("ListFriends", { success: Schema.Array(UserStatus) }),
);
```

## Serving an RPC group from Rust

An imported `RpcGroup` is served by `RpcServer`, and a TypeScript Effect client
cannot tell it from an Effect server. Every transport Effect's server has works:
a websocket, HTTP, and any byte stream (see
[HTTP and sockets](#http-and-sockets)).

A group built with Effect's `merge` holds the merged group's RPCs as the same
Rust types, whatever middleware each group adds, and implements
`Includes<MergedGroup>`. Write the shared handlers once, on a
`RpcServerBuilder<MergedGroup>`, and `include` them in each group's server.

Middleware is keyed, as in Effect. `import!` of an `RpcMiddleware.Service` gives
its key, a type with the middleware's `KEY` and `Error`. Register an
implementation with `provide::<Key>(middleware)`; its error must be the key's,
or it does not compile. It runs on each RPC whose contract lists the key, through
`Rpc.middleware` or `group.middleware(...)`, in Effect's order: a group's
middleware before an RPC's own. `build` fails when an RPC lists a key nothing
provides. Plain `middleware(m)` has no key and runs on every RPC, before keyed
middleware.

A handler or middleware reads the RPC as the served group holds it from its
`RpcContext`, as an Effect handler reads `options.rpc`:
`context.annotation_as::<bool>("acme/Remote")` gives what `Rpc.annotate` or
`group.annotateRpcs(...)` set under that key, and `context.rpc().middleware`
lists the keys of its middleware there. Only annotations whose values are JSON
cross; a `Context.Reference` the RPC does not set is `None`, so apply its
default in Rust.

### Serving an RPC group over a websocket

Keep the logic in a plain struct, as an Effect app keeps it in a service, and route each RPC
to it with `RpcServer::builder`. `build` fails if an RPC has no handler.

```rust
use std::future::ready;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use futures_util::{Stream, StreamExt};
use rsfx::http::http::Method;
use rsfx::http::{HttpRouter, HttpServer};
use rsfx::rpc::{Failure, RpcSerialization, RpcServer};
use rsfx::{SubscriptionRef, import};

import!({ Todo, TodoNotFound, TodoRpcs } from "@acme/contracts/todos");

use todo_rpcs::*;

/// The todo list. Cheap to clone, so each handler holds its own handle.
#[derive(Clone)]
struct Todos {
    list: SubscriptionRef<Vec<Todo>>,
    next_id: Arc<AtomicU64>,
}

impl Todos {
    fn new() -> Self {
        Self {
            list: SubscriptionRef::new(Vec::new()),
            next_id: Arc::new(AtomicU64::new(1)),
        }
    }

    fn get(&self, id: String) -> Result<Todo, TodoNotFound> {
        let found = self.list.get().into_iter().find(|todo| todo.id == id);
        found.ok_or(TodoNotFound { id })
    }

    fn add(&self, title: String) -> Todo {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed).to_string();
        let todo = Todo {
            id,
            title,
            done: false,
        };
        self.list.update(|list| list.push(todo.clone()));
        todo
    }

    // The RPC's error is a union, so its type is the generated enum. `?` converts each member.
    fn complete(&self, id: String) -> Result<Todo, CompleteTodoError> {
        self.list.update(|list| {
            let todo = list.iter_mut().find(|todo| todo.id == id);
            let todo = todo.ok_or(TodoNotFound { id: id.clone() })?;
            todo.done = true;
            Ok(todo.clone())
        })
    }

    /// The list now, then the list after every change.
    fn watch(&self) -> impl Stream<Item = Vec<Todo>> + use<> {
        self.list.changes()
    }
}

/// One handler per RPC. A handler takes the payload and an `RpcContext`, and returns a future of
/// the success or a `Failure`: the RPC's typed error, which `?` converts, or a defect
/// (`Failure::die`). A typed error reaches the Effect caller as its own class.
fn server(todos: Todos) -> RpcServer {
    RpcServer::builder::<TodoRpcs>()
        .handle({
            let todos = todos.clone();
            move |GetTodo { id }, _| ready(todos.get(id).map_err(Failure::Fail))
        })
        .handle({
            let todos = todos.clone();
            move |AddTodo { title }, _| ready(Ok(todos.add(title)))
        })
        .handle({
            let todos = todos.clone();
            move |CompleteTodo { id }, _| ready(todos.complete(id).map_err(Failure::Fail))
        })
        .handle_stream(move |_: WatchTodos, _| todos.watch().map(Ok))
        .build()
        .expect("every RPC has a handler")
}

#[tokio::main]
async fn main() -> std::io::Result<()> {
    let server = server(Todos::new());
    // Effect's `RpcClient.layerProtocolSocket` with `Socket.layerWebSocket` connects here.
    let router = HttpRouter::new()
        .add(
            Method::GET,
            "/rpc",
            server.websocket_handler(RpcSerialization::Json),
        )
        .expect("a valid route");
    tokio::select! {
        served = HttpServer::bind("127.0.0.1:3000").await?.serve(router) => served?,
        () = rsfx::shutdown_signal() => {}
    }
    // Waits for running handlers to finish, as Effect's server does when its scope closes.
    server.shutdown().await;
    Ok(())
}
```

### Calling the Rust server from Effect

Nothing changes on the Effect side: a Rust server is an Effect RPC server. Build the client
exactly as for a TypeScript one, here as a service other code depends on.

```ts
import { TodoRpcs } from "@acme/contracts/todos";
import { Context, Effect, Layer } from "effect";
import { RpcClient, RpcSerialization } from "effect/rpc";
import { Socket } from "effect/socket";

export class TodoClient extends Context.Service<TodoClient>()("acme/TodoClient", {
  make: RpcClient.make(TodoRpcs),
}) {
  static readonly layer = Layer.effect(this, this.make).pipe(
    Layer.provide(RpcClient.layerProtocolSocket()),
    Layer.provide(Socket.layerWebSocket("ws://127.0.0.1:3000/rpc")),
    Layer.provide(Socket.layerWebSocketConstructorGlobal),
    Layer.provide(RpcSerialization.layerJson),
  );
}

export const completeFirst = Effect.gen(function* () {
  const todos = yield* TodoClient;
  const todo = yield* todos.AddTodo({ title: "Ship it" });
  return yield* todos.CompleteTodo({ id: todo.id });
}).pipe(
  // The Rust handler's `TodoNotFound` arrives as the same class a TypeScript server would send.
  Effect.catchTag("TodoNotFound", () => Effect.succeed(undefined)),
  Effect.provide(TodoClient.layer),
);
```

### A group merged into others

The `./hosts` export of `@acme/contracts`. One engine runs in two hosts, a server and a desktop
app. Each host's group merges the engine's RPCs with its own and adds its own middleware.

```ts
import { Schema } from "effect";
import { Rpc, RpcGroup, RpcMiddleware } from "effect/rpc";
import { Todo, TodoNotFound } from "../10_contracts/01_todos.ts";
import { Unauthorized } from "../22_errors/01_admin.ts";

export const EngineRpcs = RpcGroup.make(
  Rpc.make("ArchiveTodo", { payload: { id: Schema.String }, success: Todo, error: TodoNotFound }),
);

export class SessionExpired extends Schema.TaggedError<SessionExpired>()("SessionExpired", {}) {}

export class ServerAuth extends RpcMiddleware.Service<ServerAuth>()("acme/ServerAuth", {
  error: Unauthorized,
}) {}

export class DesktopSession extends RpcMiddleware.Service<DesktopSession>()(
  "acme/DesktopSession",
  { error: SessionExpired },
) {}

// `ArchiveTodo` is one RPC in all three groups. Only the middleware errors differ.
export const ServerRpcs = EngineRpcs.merge(
  RpcGroup.make(Rpc.make("ServerStatus", { success: Schema.String })),
).middleware(ServerAuth);

export const DesktopRpcs = EngineRpcs.merge(RpcGroup.make(Rpc.make("OpenWindow"))).middleware(
  DesktopSession,
);
```

### Serving a shared RPC once, from every host

A merged group holds the RPCs of the group it merges as the same Rust types, so the engine
writes each handler once, for `EngineRpcs`, and each host includes them in its own server.

```rust
use std::future::ready;

use rsfx::rpc::{RpcClient, RpcContext, RpcError, RpcMiddleware, RpcServer};
use rsfx::{SubscriptionRef, import};

import!({ DesktopRpcs, DesktopSession, ServerAuth, ServerRpcs, SessionExpired } from "@acme/contracts/hosts");
import!({ Unauthorized } from "@acme/contracts/admin");
import!({ Todo } from "@acme/contracts/todos");

/// The engine knows nothing of the hosts or their middleware.
mod engine {
    use std::future::ready;

    use rsfx::rpc::RpcServerBuilder;
    use rsfx::{SubscriptionRef, import};

    import!({ EngineRpcs } from "@acme/contracts/hosts");
    import!({ Todo, TodoNotFound } from "@acme/contracts/todos");

    use engine_rpcs::ArchiveTodo;

    /// Every handler of `EngineRpcs`. A host passes it to `include`.
    pub fn serve(
        builder: RpcServerBuilder<EngineRpcs>,
        todos: SubscriptionRef<Vec<Todo>>,
    ) -> RpcServerBuilder<EngineRpcs> {
        builder.handle(move |ArchiveTodo { id }, _| {
            let archived = todos.update(|list| {
                let at = list.iter().position(|todo| todo.id == id)?;
                Some(list.remove(at))
            });
            // The handler fails with the RPC's own error, whichever host serves it.
            ready(archived.ok_or(TodoNotFound { id }.into()))
        })
    }
}

struct RequireSignIn;

impl RpcMiddleware for RequireSignIn {
    type Error = Unauthorized;

    async fn call(&self, context: &mut RpcContext) -> Result<(), Unauthorized> {
        match context.headers().get("authorization") {
            Some(_) => Ok(()),
            None => Err(Unauthorized {
                reason: "sign in".into(),
            }),
        }
    }
}

struct AcceptSession;

impl RpcMiddleware for AcceptSession {
    type Error = SessionExpired;

    async fn call(&self, _: &mut RpcContext) -> Result<(), SessionExpired> {
        Ok(())
    }
}

fn server(todos: SubscriptionRef<Vec<Todo>>) -> RpcServer {
    RpcServer::builder::<ServerRpcs>()
        .provide::<ServerAuth>(RequireSignIn)
        // `ServerRpcs` includes `EngineRpcs`, so the engine's handlers serve it.
        .include(|builder| engine::serve(builder, todos))
        .handle(|_: server_rpcs::ServerStatus, _| ready(Ok("up".to_string())))
        .build()
        .expect("every RPC has a handler")
}

fn desktop(todos: SubscriptionRef<Vec<Todo>>) -> RpcServer {
    RpcServer::builder::<DesktopRpcs>()
        .provide::<DesktopSession>(AcceptSession)
        .include(|builder| engine::serve(builder, todos))
        .handle(|_: desktop_rpcs::OpenWindow, _| ready(Ok(())))
        .build()
        .expect("every RPC has a handler")
}

use server_rpcs::{ArchiveTodo, ArchiveTodoFailure};

/// `None` when there is no such todo. A caller gets the middleware errors of the group it calls
/// through: `server_rpcs::ArchiveTodoFailure` holds `Unauthorized`, and the one in
/// `desktop_rpcs` holds `SessionExpired`.
async fn archive(
    client: &RpcClient<ServerRpcs>,
    id: &str,
) -> Result<Option<Todo>, RpcError<ArchiveTodoFailure>> {
    match client.call(ArchiveTodo { id: id.into() }).await {
        Ok(todo) => Ok(Some(todo)),
        Err(RpcError::Failure(ArchiveTodoFailure::TodoNotFound(_))) => Ok(None),
        Err(other) => Err(other),
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let todos = SubscriptionRef::new(Vec::new());
    let (server, _desktop) = (server(todos.clone()), desktop(todos));
    // No `authorization` header, so `RequireSignIn` answers with `Unauthorized`.
    let client = RpcClient::<ServerRpcs>::memory(&server);
    println!("{:?}", archive(&client, "1").await);
    Ok(())
}
```

## Calling TypeScript from Rust

`RpcClient` calls an Effect RPC server the way Effect's own client does. A call
returns the success, or an `RpcError` whose `Failure` is the RPC's typed error.
`call_with` and `stream_with` take `CallOptions`, for headers and a parent span.
`RpcClient::http` and `RpcClient::socket` connect over the other transports.

### Calling an Effect RPC server from Rust

`RpcClient` calls any Effect RPC server, written in TypeScript or Rust. Wrap it in a struct
that speaks your domain, the way an Effect service wraps its `RpcClient`.

```rust
use futures_util::StreamExt;
use rsfx::import;
use rsfx::rpc::{CallOptions, RpcClient, RpcError, RpcSerialization};

import!({ Todo, TodoNotFound, TodoRpcs } from "@acme/contracts/todos");

use todo_rpcs::*;

/// The TypeScript todo service, as Rust code sees it. Cheap to clone: clones share one connection.
#[derive(Clone)]
struct TodoService {
    client: RpcClient<TodoRpcs>,
}

impl TodoService {
    async fn connect(url: &str) -> Result<Self, rsfx::rpc::RpcClientError> {
        // Reconnects with Effect's default retry policy if the socket drops.
        let client = RpcClient::websocket(url, RpcSerialization::Json).await?;
        Ok(Self { client })
    }

    /// `None` when there is no such todo. The other errors are not the caller's to handle.
    async fn find(&self, id: &str) -> Result<Option<Todo>, RpcError<TodoNotFound>> {
        match self.client.call(GetTodo { id: id.into() }).await {
            Ok(todo) => Ok(Some(todo)),
            // The RPC's typed error, decoded into the imported type.
            Err(RpcError::Failure(TodoNotFound { .. })) => Ok(None),
            // `Defect`, `Interrupted` or `Client`: the server died, the call was interrupted,
            // or the transport failed.
            Err(other) => Err(other),
        }
    }

    async fn add(&self, title: &str, request_id: &str) -> Result<Todo, Box<dyn std::error::Error>> {
        // Headers reach the server's middleware, as `RpcClient`'s `withHeaders` sends them.
        let options = CallOptions::default().header("x-request-id", request_id);
        let title = title.into();
        Ok(self.client.call_with(AddTodo { title }, options).await?)
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let todos = TodoService::connect("ws://127.0.0.1:3000/rpc").await?;
    let added = todos.add("Ship it", "first").await?;
    println!("found again: {:?}", todos.find(&added.id).await?);

    // A stream RPC returns a `Stream`. Dropping it interrupts the stream on the server.
    let mut lists = todos.client.stream(WatchTodos).take(3);
    while let Some(list) = lists.next().await {
        println!("{} todos", list?.len());
    }
    Ok(())
}
```

## Typed errors

An RPC's errors are Rust types: the imported error itself when there is one, or
an enum named after the RPC (`CompleteTodoError`) when its error is a union. The
enum has a `From` for each member, so `?` and `.into()` work on the shared error
types. A handler fails with a `Failure`: `Fail` with that error, or `Die` with a defect.
`?` on the RPC's own error gives `Fail`. A member of a union converts in two steps,
so write `.map_err(CompleteTodoError::from)?`.

A caller also gets the errors of the group's middleware, as Effect's
`Rpc.exitSchema` adds them. When middleware adds errors, the group's module has
`{Rpc}Failure` (`DeleteTodoFailure`), the RPC's error and the middleware's
together, and `RpcClient` returns it. In generic code it is
`<R as Member<G>>::Failure`.

A failure the RPC has no typed error for is a defect: return
`Err(Failure::die(...))`, as `Effect.die`. Prefer it to `rsfx::die`, which panics,
and so ends the whole process under `panic = "abort"`. A panic is a defect too, and
crosses as Effect's default handler sends a thrown error. Handle the TypeScript side as in
[Error handling](https://github.com/Effect-TS/effect/blob/effect%404.2.2/LLMS.md#error-handling).

### A contract with middleware

The `./admin` export of `@acme/contracts`. `AdminAuth` can reject any call with
`Unauthorized`, so Effect's `Rpc.exitSchema` adds it to every RPC's errors, and so does rsfx.

```ts
import { Schema } from "effect";
import { Rpc, RpcGroup, RpcMiddleware } from "effect/rpc";
import { TodoNotFound } from "../10_contracts/01_todos.ts";

export class Unauthorized extends Schema.TaggedError<Unauthorized>()("Unauthorized", {
  reason: Schema.String,
}) {}

export class AdminAuth extends RpcMiddleware.Service<AdminAuth>()("acme/AdminAuth", {
  error: Unauthorized,
}) {}

export const AdminRpcs = RpcGroup.make(
  // Its handler fails with `TodoNotFound`. A caller gets `DeleteTodoFailure`, with a variant
  // for `TodoNotFound` and one for `Unauthorized`.
  Rpc.make("DeleteTodo", { payload: { id: Schema.String }, error: TodoNotFound }),
  // No error of its own, so a caller's `ClearDoneFailure` is `Unauthorized`.
  Rpc.make("ClearDone", { success: Schema.Number }),
).middleware(AdminAuth);
```

### Serving a group with middleware

`import!` of an `RpcMiddleware.Service` gives its key. Implement the middleware with
`RpcMiddleware` and register it with `provide::<Key>`; its error must be the key's. It runs
before each handler of an RPC that lists the key, can reject the call with that error, and can
hand the handler a value through `context.provide`.

```rust
use std::future::ready;

use rsfx::http::http::Method;
use rsfx::http::{HttpRouter, HttpServer};
use rsfx::rpc::{RpcContext, RpcMiddleware, RpcSerialization, RpcServer};

use rsfx::{SubscriptionRef, import};

import!({ AdminAuth, AdminRpcs, Unauthorized } from "@acme/contracts/admin");
import!({ Todo, TodoNotFound } from "@acme/contracts/todos");

use admin_rpcs::*;

/// Who `RequireToken` let in, for handlers to read.
#[derive(Clone)]
struct Admin(String);

/// The Rust side of the contract's `AdminAuth`.
struct RequireToken {
    token: String,
}

impl RpcMiddleware for RequireToken {
    type Error = Unauthorized;

    async fn call(&self, context: &mut RpcContext) -> Result<(), Unauthorized> {
        let header = context.headers().get("authorization");
        if header.and_then(|value| value.strip_prefix("Bearer ")) != Some(self.token.as_str()) {
            // The caller's Effect sees its own `Unauthorized`, whichever RPC it called.
            return Err(Unauthorized {
                reason: "a valid admin token".into(),
            });
        }
        context.provide(Admin("root".into()));
        Ok(())
    }
}

fn server(token: String, todos: SubscriptionRef<Vec<Todo>>) -> RpcServer {
    RpcServer::builder::<AdminRpcs>()
        // `build` fails if an RPC lists a middleware nothing provides.
        .provide::<AdminAuth>(RequireToken { token })
        .handle({
            let todos = todos.clone();
            move |DeleteTodo { id }, context: RpcContext| {
                // The middleware ran first, so a handler can count on what it provides.
                let Some(Admin(admin)) = context.get::<Admin>() else {
                    unreachable!("RequireToken provides Admin");
                };
                let removed = todos.update(|list| {
                    let before = list.len();
                    list.retain(|todo| todo.id != id);
                    list.len() < before
                });
                println!("{admin} deleted {id}: {removed}");
                // A handler fails with the RPC's own error. The middleware's errors are its own.
                ready(match removed {
                    true => Ok(()),
                    false => Err(TodoNotFound { id }.into()),
                })
            }
        })
        .handle(move |_: ClearDone, _| {
            let cleared = todos.update(|list| {
                let before = list.len();
                list.retain(|todo| !todo.done);
                before - list.len()
            });
            // `Schema.Number` keeps a newtype, which reads and writes `NaN` as Effect does.
            ready(Ok(ClearDoneSuccess(cleared as f64)))
        })
        .build()
        .expect("every RPC has a handler")
}

#[tokio::main]
async fn main() -> std::io::Result<()> {
    let token = std::env::var("ADMIN_TOKEN").unwrap_or_default();
    let server = server(token, SubscriptionRef::new(Vec::new()));
    // RPC over HTTP, for Effect's `RpcClient.layerProtocolHttp`: one POST per batch of calls.
    let router = HttpRouter::new()
        .add(
            Method::POST,
            "/admin",
            server.http_handler(RpcSerialization::Json),
        )
        .expect("a valid route");
    HttpServer::bind("127.0.0.1:3001")
        .await?
        .serve(router)
        .await
}
```

### More examples

- **[Handling a Rust server's errors in Effect](./ai-docs/src/22_errors/10_handle-errors.ts)**:
  Every typed error the Rust side returns arrives as the contract's own class, so `catchTag`
  works unchanged. A Rust panic arrives as a defect, as a thrown error in an Effect handler does.

## Streams and cancel

An RPC with `stream: true` is a Rust `Stream` on both sides. Cancel is Rust's
`Drop`: when the Effect caller interrupts, rsfx drops the handler's future or
stream, and dropping a client's stream interrupts it on the server.

- `rsfx::ensuring(future, cleanup)` is `Effect.ensuring`: async cleanup the
  interrupt waits for.
- `rsfx::uninterruptible(future)` is `Effect.uninterruptible`: an interrupt
  waits until it ends.
- Start background work with `rsfx::Fiber::spawn`, not `tokio::spawn`: a fiber
  is interrupted with its parent and waits for its cleanup, and tests can see
  it.

Live data is a whole value, streamed whole on every change: keep it in a
`SubscriptionRef`, or re-run its query whenever a write invalidates its
`Reactivity` keys (`SqlClient::reactive`). The screen holds the latest value in
a `Query.StreamService`. Messages that are not a value, such as log lines, go
through a `PubSub`, whose `Subscription` is a `Stream`.

### Streams, cancel and cleanup

A stream handler returns any `Stream` of results. When the Effect caller interrupts, rsfx
drops the handler's future or stream, so `Drop` runs where Effect would run a finalizer.

```rust
use std::future::ready;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use futures_util::StreamExt;
use rsfx::http::http::Method;
use rsfx::http::{HttpRouter, HttpServer};
use rsfx::rpc::{RpcSerialization, RpcServer};
use rsfx::{SubscriptionRef, clock, ensuring, import};

import!({ Todo, TodoNotFound, TodoRpcs } from "@acme/contracts/todos");

use todo_rpcs::*;

/// How many callers watch the list. A watcher counts until its stream is dropped.
#[derive(Clone, Default)]
struct Watchers(Arc<AtomicUsize>);

struct Watching(Arc<AtomicUsize>);

impl Watchers {
    fn enter(&self) -> Watching {
        self.0.fetch_add(1, Ordering::Relaxed);
        Watching(Arc::clone(&self.0))
    }
}

// Runs when the caller interrupts the stream, or the connection closes.
impl Drop for Watching {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

async fn save(todos: &SubscriptionRef<Vec<Todo>>, todo: Todo) -> Todo {
    // `rsfx::clock`, not `tokio::time`, so a test's `TestClock` drives it.
    clock::sleep(Duration::from_millis(50)).await;
    todos.update(|list| list.push(todo.clone()));
    todo
}

fn server(todos: SubscriptionRef<Vec<Todo>>, watchers: Watchers) -> RpcServer {
    RpcServer::builder::<TodoRpcs>()
        .handle_stream({
            let todos = todos.clone();
            move |_: WatchTodos, _| {
                let watching = watchers.enter();
                // The stream owns `watching`, so dropping the stream drops it.
                todos.changes().map(move |list| {
                    let _ = &watching;
                    Ok(list)
                })
            }
        })
        .handle({
            let todos = todos.clone();
            move |AddTodo { title }, _| {
                let todos = todos.clone();
                let todo = Todo {
                    id: title.clone(),
                    title,
                    done: false,
                };
                // Async cleanup that the interrupt waits for, as `Effect.ensuring`. `Drop`
                // cannot await, so use this when the cleanup does I/O.
                let saved = async move { Ok(save(&todos, todo).await) };
                ensuring(saved, async {
                    println!("AddTodo finished or was interrupted")
                })
            }
        })
        .handle({
            let todos = todos.clone();
            move |GetTodo { id }, _| {
                let found = todos.get().into_iter().find(|todo| todo.id == id);
                ready(found.ok_or(TodoNotFound { id }.into()))
            }
        })
        .handle(move |CompleteTodo { id }, _| {
            let found = todos.get().into_iter().find(|todo| todo.id == id);
            ready(found.ok_or(CompleteTodoError::from(TodoNotFound { id }).into()))
        })
        .build()
        .expect("every RPC has a handler")
}

#[tokio::main]
async fn main() -> std::io::Result<()> {
    let server = server(SubscriptionRef::new(Vec::new()), Watchers::default());
    let router = HttpRouter::new()
        .add(
            Method::GET,
            "/rpc",
            server.websocket_handler(RpcSerialization::Json),
        )
        .expect("a valid route");
    // A test passes `PORT=0` for a free port, and `RustProgram` reads which one it got.
    let port = std::env::var("PORT").unwrap_or_else(|_| "3000".into());
    tokio::select! {
        served = HttpServer::bind(("127.0.0.1", port.parse().unwrap_or(3000))).await?.serve(router) => served?,
        () = rsfx::shutdown_signal() => {}
    }
    // Drops every open stream, so each `Watching` runs its `Drop`.
    server.shutdown().await;
    Ok(())
}
```

## Tracing

Rust spans are `tracing` spans. Each RPC call runs in one named `rpc.server`
that carries the Effect caller's `trace_id` and `span_id`, so spans opened in a
handler nest under it, and an `RpcClient` call inside a handler continues the
caller's trace. Each `rsfx::sql` statement is a span too. Export them with any
`tracing` subscriber. For the TypeScript side, see Effect's
[Observability](https://github.com/Effect-TS/effect/blob/effect%404.2.2/LLMS.md#observability).

### One trace across both languages

A Rust gateway in front of a TypeScript todo service. The Effect caller's trace runs through
the Rust handler and on into the TypeScript server, with no code to carry it.

```rust
use futures_util::StreamExt;
use rsfx::import;
use rsfx::rpc::{
    Failure, Member, Rpc, RpcClient, RpcContext, RpcError, RpcSerialization, RpcServer, Unary,
};
use tracing::Instrument;

import!({ TodoRpcs } from "@acme/contracts/todos");

use todo_rpcs::*;

/// Forwards one call upstream. An upstream failure that is not the RPC's typed error is a
/// defect, as it would be in an Effect handler that let it through.
async fn forward<R>(
    upstream: &RpcClient<TodoRpcs>,
    payload: R,
) -> Result<R::Success, Failure<R::Error>>
where
    // A call fails with the group's `Failure`. `TodoRpcs` has no middleware, so that is the
    // RPC's own `Error`, which the handler returns.
    R: Rpc<Kind = Unary> + Member<TodoRpcs, Failure = <R as Rpc>::Error>,
    R::Error: std::fmt::Debug,
{
    match upstream.call(payload).await {
        Ok(success) => Ok(success),
        Err(RpcError::Failure(error)) => Err(error.into()),
        // The upstream's defect stays one; a call that never got an answer becomes one.
        Err(RpcError::Defect(defect)) => Err(Failure::Die(defect)),
        Err(other) => Err(Failure::die(other.to_string())),
    }
}

fn gateway(upstream: RpcClient<TodoRpcs>) -> RpcServer {
    RpcServer::builder::<TodoRpcs>()
        .handle({
            let upstream = upstream.clone();
            move |payload: GetTodo, context: RpcContext| {
                let upstream = upstream.clone();
                // The call runs in a `tracing` span named `rpc.server`, which carries the Effect
                // caller's `trace_id` and `span_id`. `context.span()` reads the same ids.
                let trace_id = context.span().map(|span| span.trace_id.clone());
                async move {
                    tracing::info!(?trace_id, id = %payload.id, "forwarding GetTodo");
                    // Spans opened here nest under `rpc.server`. The upstream call's span is a
                    // child of the caller's, so one trace covers all three processes.
                    forward(&upstream, payload)
                        .instrument(tracing::info_span!("todos.upstream"))
                        .await
                }
            }
        })
        .handle({
            let upstream = upstream.clone();
            move |payload: AddTodo, _| {
                let upstream = upstream.clone();
                async move { forward(&upstream, payload).await }
            }
        })
        .handle({
            let upstream = upstream.clone();
            move |payload: CompleteTodo, _| {
                let upstream = upstream.clone();
                async move { forward(&upstream, payload).await }
            }
        })
        // A stream forwards as a stream: dropping it here interrupts it upstream.
        .handle_stream(move |payload: WatchTodos, _| {
            upstream
                .stream(payload)
                .map(|list| list.map_err(|error| Failure::die(error.to_string())))
        })
        .build()
        .expect("every RPC has a handler")
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let upstream = RpcClient::websocket("ws://127.0.0.1:3000/rpc", RpcSerialization::Json).await?;
    // Serve it as "Serving an RPC group over a websocket" does. Export the spans with any
    // `tracing` subscriber, such as `tracing-opentelemetry`.
    let _gateway = gateway(upstream);
    Ok(())
}
```

## Fibers, the clock, schedules and shared state

Rust already has `async`, tasks and channels. rsfx adds the pieces of Effect's
runtime that make cancel and tests behave as they do in Effect:

- `Fiber::spawn` is `Effect.forkChild`: `interrupt` stops the fiber and waits
  for its cleanup, and `join` returns its `Exit`.
- `FiberMap` is Effect's: background jobs by key. `run` replaces and interrupts
  the key's fiber, or keeps it with `run_with` and `only_if_missing`; `remove`,
  `clear` and `close` wait for cleanup. `FiberSet` has no keys and `FiberHandle`
  holds one fiber. Dropping the last clone interrupts every fiber without
  waiting. A fiber that holds a clone of its own map keeps the map alive, so end
  that one with `close()` or tie it to a scope with `make(&scope)`.
- `rsfx::clock` (`sleep`, `timeout`, `now`) is `Clock`. Outside a test it is
  tokio's; under `@rsfx/vitest` it follows the test's `TestClock`.
- `SubscriptionRef` is Effect's: a value with `get`, `set`, `update` and
  `update_some`, whose `changes` stream starts with the current value. Streamed
  from an RPC, it is a live value on the Effect side.
- `PubSub` is Effect's: `bounded` (a publish waits for room), `dropping`,
  `sliding` and `unbounded`, each with an optional replay. `subscribe` answers
  a `Subscription`, unsubscribed when dropped, with `take`, `take_all`,
  `take_up_to` and `take_between`; as a `Stream` it ends when the PubSub shuts
  down. A take on a shut down PubSub interrupts its fiber.
- `Queue` is Effect's: `bounded` (an offer waits for room), `dropping`,
  `sliding` and `unbounded`, with each message going to one of its takers.
  `take`, `take_all`, `take_n` and `take_between` answer `Ok(None)` once the
  queue `end`ed and `Err` once it `fail`ed, after the messages already offered.
  `end_with` is `Queue.into`: it runs a producer and ends the queue however the
  producer ends, once it has started. `stream` is `Stream.fromQueue`. A take on
  a shut down or interrupted queue interrupts its fiber, and waits forever
  outside one, so run both sides with `Fiber::spawn`. For one consumer and none of this, use tokio's `mpsc`.
- `Deferred` is Effect's: a result set once (`succeed`, `fail`, `done`) for all
  who `wait`. `complete` runs a future and settles it even when the future
  panics or is dropped, once it has started. `exit` waits for the `Exit`, for callers outside a fiber.
- `Latch` is Effect's: `wait` returns once it is `open`, and `release` lets
  through only who waits now.
- `rsfx::retry` and `rsfx::repeat` are `Effect.retry` and `Effect.repeat`,
  with `retry_or_else` and `repeat_or_else`. They take a `Schedule` or
  `schedule::Options` (`schedule`, `times`, `r#while`, `until`). Schedules are
  Effect's: `spaced`, `fixed`, `windowed`, `exponential`, `fibonacci`, `recurs`
  and `during`, combined with `min`, `max` and `concat`, and changed with
  `jittered`, `up_to_times`, `up_to_duration`, `modify_delay` and `r#while`. A
  schedule here has no input or output: `repeat` answers the last value.
  `Schedule::to_step` steps one by hand. `Schedule::delay(n)` answers one delay
  by its count, for a retry whose count is stored. Give backoff that many
  programs share `jittered`, so they do not all come back at once. `rsfx::schedule` is `Effect.schedule`,
  which waits before the first run too and answers how many times it ran, and
  `rsfx::delay` is `Effect.delay`.
- `rsfx::cron::Cron` is Effect's, in any `chrono::TimeZone`:
  `Cron::parse("0 9 * * MON-FRI", chrono_tz::Europe::Berlin)?`, or `Cron::make`
  from `Fields`. `next`, `prev` and `sequence` answer UTC times, and `next` is
  `None` for a date that never comes. `on_dst_overlap` picks which run counts
  when clocks move back and an hour comes twice. `Schedule::cron(cron)` waits
  for each match: use it with `rsfx::schedule`, as `repeat` runs once at the start.
- `Semaphore` is Effect's: `take`, `release`, `with_permits`. A dropped wait or
  `with_permits` gives back what it took.
- `PartitionedSemaphore` is Effect's: permits that keys share, such as downloads
  by host. Waiting keys take turns, so a long queue on one cannot starve another.
- `RcMap` is Effect's: `get` looks a key up once and shares the resource until
  the last scope holding it closes, then keeps it for its `idle_time_to_live`.
  `rsfx::scoped` is `Effect.scoped`, closing a new `Scope` however its work ends.
- `rsfx::shutdown_signal()` resolves on Ctrl-C, or when a test stops the
  program.

### A background job with Fiber, clock and SubscriptionRef

A service that refreshes a value in the background. `Fiber::spawn` is `Effect.forkChild`:
interrupting the fiber waits for its cleanup. `SubscriptionRef` is Effect's: a value whose
changes are a stream. `rsfx::clock` is the `Clock` a test can drive.

```rust
use std::time::{Duration, SystemTime};

use futures_util::StreamExt;
use rsfx::{Exit, Fiber, Never, SubscriptionRef, clock, ensuring};

/// When the todos were last synced. Readers watch `last_sync.changes()`.
struct SyncService {
    last_sync: SubscriptionRef<Option<SystemTime>>,
    job: Fiber<(), Never>,
}

impl SyncService {
    fn start(every: Duration) -> Self {
        let last_sync = SubscriptionRef::new(None);
        let job = Fiber::spawn({
            let last_sync = last_sync.clone();
            let work = async move {
                loop {
                    // Under `@rsfx/vitest`, this sleep follows the test's `TestClock`.
                    clock::sleep(every).await;
                    last_sync.set(Some(clock::now()));
                }
            };
            // Runs however the fiber ends, and `interrupt` waits for it, as `Effect.ensuring`.
            ensuring(work, async { println!("sync stopped") })
        });
        Self { last_sync, job }
    }

    /// Interrupts the job and waits until its cleanup has run, as `Fiber.interrupt`.
    async fn stop(self) {
        // The job never ends on its own, so its `Exit` is always an interrupt.
        if let Exit::Failure { cause } = self.job.interrupt().await {
            assert!(cause.is_interrupted_only());
        }
    }
}

#[tokio::main]
async fn main() {
    let sync = SyncService::start(Duration::from_millis(10));
    // `changes` starts with the current value, then each new one.
    let seen: Vec<_> = sync.last_sync.changes().take(3).collect().await;
    println!("saw {} values", seen.len());
    sync.stop().await;
}
```

## Files and platform errors

`rsfx::file_system` is Effect's `FileSystem` as `NodeFileSystem` behaves, for
code that wants its errors: every call fails with a `PlatformError` that names
the operation, the path and a reason (`NotFound`, `PermissionDenied`, `Busy`)
that is the same on every OS. They are free functions, like `tokio::fs`. Where
Effect takes an options object, the plain name uses its defaults and the `_with`
one takes the options:

```rust
use rsfx::SystemErrorTag;
use rsfx::file_system::{self as fs, RemoveOptions};

fs::write_file_string("settings.json", "{}").await?;
fs::remove_with("cache", RemoveOptions { recursive: true, force: true }).await?;

match fs::read_file_string("settings.json").await {
    Err(error) if error.tag() == Some(SystemErrorTag::NotFound) => defaults(),
    text => parse(&text?),
}
```

- `make_temp_directory_scoped` and `make_temp_file_scoped` remove what they made
  when the `Scope` closes. An open `File` closes when dropped.
- `stream` reads a file in chunks. To write one, `open_with` it and `write_all`.
- `glob("src/**/*.rs")` answers the paths that match, relative to the current
  folder, or to the `root` of `glob_with`. It takes a list of patterns too, where
  one after `!` excludes, or a `PathFilter`: `gitignore(&text)` or
  `PathFilter::select(["**"])?.restrict(gitignore(&text))`. A folder nothing can
  match is never read, and a pattern that is wrong is a `BadArgument`.
- `watch("logs").await?`, behind the feature `watch`, is a stream of what is
  created, updated and removed in a folder, from the moment it returns until it
  is dropped. `watch_with` watches the folders below it too. One change can be
  several events, so wait for them to settle before slow work. `Rescan` means
  some were lost: read the folder again.
- Code of your own that asks the OS for something gets the same errors with
  `PlatformError::from_io("Module", "method", error).with_path(path)`.
- `PlatformError` stays inside Rust. Give an RPC its contract's error.

## Paths, globs and ignore files

`rsfx::glob`, `rsfx::path_filter` and `rsfx::ignore_file` are Effect's `Glob`,
`PathFilter` and `IgnoreFile`, and match exactly as they do. Compile a
`Glob::new("src/**/*.ts")` once and ask `is_match` many times; build a
`PathFilter` from patterns with `select(["src/**", "!**/*.test.ts"])?` or from a
file with `gitignore`, and ask `excludes(path, is_directory)`. Patterns use `/`
on every OS. So do paths given as text, while a `&Path` is read as its OS writes
it, so pass Windows paths as a `&Path`. A `PathFilter` takes paths relative to
its root and panics on an absolute `&Path`: `strip_prefix` the root first.
`rsfx::path` holds only what `std::path`
lacks of Effect's `Path`: `normalize`, `relative`, `resolve`, `resolve_within`,
`from_file_url` and `to_file_url`.

## Child processes

`rsfx::process`, behind the `process` feature, is `effect/process`. A `Command`
describes a program or a pipeline, and a `ChildProcessSpawner` runs it: take an
`Arc<dyn ChildProcessSpawner>`, give it `TokioChildProcessSpawner`, and in a
test give it your own. `lines`, `string` and `exit_code` run a command to its
end. `spawn` answers a handle, and closing its `Scope` kills the process, unless
it is `detached(true)` or was `unref`ed. Dropping the handle does not. What the
process started ends with it, except on Windows if the process has already
exited, and on Unix with `detached(false)`. A process the scope may not end, such
as one that became root, is left running with a `tracing` warning. Where Effect has a `Stream` or a `Sink`, the handle has an
`AsyncRead` or an `AsyncWrite`. As in Effect, `env` replaces the inherited
environment unless `extend_env(true)`. `process::command_line` is `CommandLine`:
`quote`, `join`, `display` and `parse`.

### Running programs with ChildProcessSpawner

A service that runs `git`. It takes the spawner as a trait object, so a test can give it one
that starts nothing.

```rust
use std::sync::Arc;
use std::time::Duration;

use rsfx::process::{ChildProcessSpawner, Command, CommandOutput, TokioChildProcessSpawner};
use rsfx::{PlatformError, scoped};
use tokio::io::{AsyncBufReadExt, BufReader};

struct GitService {
    spawner: Arc<dyn ChildProcessSpawner>,
}

impl GitService {
    /// Runs to the end and answers stdout, whatever the exit code: `spawn` when it matters. No
    /// shell reads the arguments.
    async fn latest_subjects(&self) -> Result<Vec<String>, PlatformError> {
        let command = Command::make("git", ["rev-list", "--max-count=5", "HEAD"])
            .pipe_to(Command::make(
                "git",
                ["log", "--no-walk", "--format=%s", "--stdin"],
            ))
            // `env` alone would replace the environment, `PATH` included.
            .env([("GIT_PAGER", "cat")])
            .extend_env(true);
        self.spawner.lines(&command).await
    }

    /// Reads the output while the process runs.
    async fn clone_repo(&self, url: &str) -> Result<bool, PlatformError> {
        let command = Command::make("git", ["clone", "--progress", url])
            // A pipe nobody reads blocks the process once it is full.
            .stdout(CommandOutput::Ignore)
            // SIGTERM first, then SIGKILL if it is still there.
            .force_kill_after(Duration::from_secs(5));
        // The process never outlives the scope, however this future ends.
        scoped(|scope| async move {
            let mut handle = self.spawner.spawn(&command, &scope).await?;
            if let Some(stderr) = handle.stderr.take() {
                let mut lines = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    println!("{line}");
                }
            }
            Ok(handle.exit_code().await? == 0)
        })
        .await
    }
}

#[tokio::main]
async fn main() -> Result<(), PlatformError> {
    let git = GitService {
        spawner: Arc::new(TokioChildProcessSpawner),
    };
    println!("{:?}", git.latest_subjects().await?);
    git.clone_repo("https://github.com/ilaigibb/effect-rs")
        .await?;
    Ok(())
}
```

## Testing across both languages

`@rsfx/vitest` runs a Rust program inside an Effect test, the way
`@effect/vitest` runs Effect code, and hands real `effect/rpc` clients to it.
Write the test as Effect's
[Testing](https://github.com/Effect-TS/effect/blob/effect%404.2.2/LLMS.md#testing-effect-programs)
section shows.

Install `@rsfx/vitest` beside `@rsfx/codegen`, at the same version. Give the
program a feature that turns on rsfx's `testing` feature, and build with it for
tests. It costs nothing until a test starts the program; leave it off for
release builds.

```toml
[features]
testing = ["rs-effx/testing"]
```

`program.settle` waits until the program is idle and what it sent has arrived.
It sees requests and work started with `Fiber::spawn`, not a bare
`tokio::spawn`. Under `TestHost.layer()`, `TestHost.settle` waits for every
program as well as the UI. Sleep with `rsfx::clock`, so `TestClock.adjust`
drives the program's sleeps in time order with the test's own. To catch a sleep
that skips it, add this to `clippy.toml`:

```toml
disallowed-methods = [
  { path = "tokio::time::sleep", reason = "use rsfx::clock::sleep, which tests can drive" },
  { path = "tokio::time::timeout", reason = "use rsfx::clock::timeout, which tests can drive" },
  { path = "std::time::SystemTime::now", reason = "use rsfx::clock::now, which tests can drive" },
]
```

### Testing a Rust server from an Effect test

`RustProgram.make` starts the program with `RSFX_TEST=1` and waits until it listens. Closing
the test's scope stops it. Build it first with the feature that turns on `rs-effx/testing`:
`cargo build -p ai-docs --features testing --example streams`.

```ts
import { NodeServices } from "@effect/platform-node";
import { assert, describe, it } from "@effect/vitest";
import { RustProgram } from "@rsfx/vitest";
import { TodoRpcs } from "@acme/contracts/todos";
import { Effect, Fiber, Stream } from "effect";
import { TestClock } from "effect/testing";

// A program from `cargo build`. Pass the port through the environment, so tests never clash.
const todoServer = RustProgram.make({
  command: "target/debug/examples/streams",
  env: { PORT: "0" },
});

describe("the Rust todo server", () => {
  it.effect("adds a todo that watchers see", () =>
    Effect.gen(function* () {
      const program = yield* todoServer;
      // A real Effect client, as `RpcTest.makeClient` gives for a TypeScript server.
      const todos = yield* program.client(TodoRpcs);
      const lists = yield* Effect.forkChild(Stream.runCollect(Stream.take(todos.WatchTodos(), 2)));
      // `AddTodo` sleeps on `rsfx::clock`. Settle so the sleep is on the clock, then move it.
      const added = yield* Effect.forkChild(todos.AddTodo({ title: "Ship it" }));
      yield* program.settle;
      yield* TestClock.adjust("50 millis");
      assert.strictEqual((yield* Fiber.join(added)).title, "Ship it");
      const [before, after] = yield* Fiber.join(lists);
      assert.deepStrictEqual([before?.length, after?.length], [0, 1]);
    }).pipe(Effect.provide(NodeServices.layer)),
  );

  it.effect("fails with the contract's error", () =>
    Effect.gen(function* () {
      const program = yield* todoServer;
      const todos = yield* program.client(TodoRpcs);
      const error = yield* Effect.flip(todos.GetTodo({ id: "missing" }));
      // The Rust handler's `TodoNotFound` is the contract's class, not a copy of it.
      assert.strictEqual(error._tag, "TodoNotFound");
    }).pipe(Effect.provide(NodeServices.layer)),
  );
});
```

### More examples

- **[Checking that every contract means the same in both languages](./ai-docs/src/40_testing/10_roundtrip.rs)**:
  Effect's `Arbitrary` makes random values of every type the workspace imports, Rust decodes
  and encodes each, and the test fails on the first that comes back different. Turn on rsfx's
  `roundtrip` feature in `[dev-dependencies]`. The seed is fixed, so a failure repeats; set
  `RSFX_ROUNDTRIP_SEED` to try other values.

## HTTP and sockets

`rsfx::http` is `effect/http` on hyper: `HttpServer`, `HttpRouter` with
Effect's path syntax, `HttpClient`, and trace headers. `rsfx::socket` is
`effect/socket`: a `Socket` over a websocket or any byte stream, such as a TCP
or QUIC stream. An `RpcServer` serves over all of them at once.

Requests, responses and headers are the `http` crate's, with one `Body` type, so
`HttpClientRequest` is only a builder and `http_client_response` a module of
functions. `HttpClient::make` turns any function into a client, for tests.

`HttpStaticServer` serves a folder and `Multipart` reads uploads. With only
those pieces needed, `Etag` and `mime::get_type` stand on their own.

`rsfx::http_api` is `effect/http-api`. Import an `HttpApi` from TypeScript and
Rust serves it so Effect's `HttpApiClient` cannot tell it from `HttpApiBuilder`,
and calls it, Effect's server included, as `HttpApiClient.make` does. A
`StreamUint8Array` payload or success is a `Body` that is never held whole, for
big files: the handler reads it as it arrives, and a payload's `maxBytes` caps
it. Any other payload is read whole, so a server that takes requests from
strangers sets `HttpApiBuilder::max_body_size`, Effect's `MaxBodySize`, which
has no default. Bytes (`asUint8Array`) and text (`asText`) cross as `Bytes` and `String`,
a success answering with the `contentType` they declare, such as `text/html`,
and a `WithHeaders` success as `WithHeaders { body, headers }`, its headers
read and written like request headers. An endpoint Rust cannot make yet (a
stream of values, several successes, a form response, middleware) fails where it is
named, and so does serving its API. To declare an
`HttpApi` in Rust instead, see the
[conformance `HttpApi`](./packages/effect/core/examples/http_api_conformance/api.rs).

### One RPC server on every transport

An `RpcServer` serves any number of transports at once: a websocket and RPC over HTTP on one
`HttpRouter`, next to plain HTTP routes, and raw TCP (or QUIC) streams with `serve_socket`.

```rust
use std::future::ready;

use futures_util::StreamExt;
use rsfx::http::http::{Method, Request, Response};
use rsfx::http::{Body, HttpRouter, HttpServer};
use rsfx::rpc::{Failure, RpcClient, RpcSerialization, RpcServer, serve_socket};
use rsfx::socket::Socket;
use rsfx::{SubscriptionRef, import};
use tokio::net::{TcpListener, TcpStream};

import!({ Todo, TodoNotFound, TodoRpcs } from "@acme/contracts/todos");

use todo_rpcs::*;

fn server(todos: SubscriptionRef<Vec<Todo>>) -> RpcServer {
    let find = |todos: &SubscriptionRef<Vec<Todo>>, id: String| {
        let found = todos.get().into_iter().find(|todo| todo.id == id);
        found.ok_or(TodoNotFound { id })
    };
    RpcServer::builder::<TodoRpcs>()
        .handle({
            let todos = todos.clone();
            move |GetTodo { id }, _| ready(find(&todos, id).map_err(Failure::Fail))
        })
        .handle({
            let todos = todos.clone();
            move |AddTodo { title }, _| {
                let todo = Todo {
                    id: title.clone(),
                    title,
                    done: false,
                };
                todos.update(|list| list.push(todo.clone()));
                ready(Ok(todo))
            }
        })
        .handle({
            let todos = todos.clone();
            move |CompleteTodo { id }, _| {
                ready(find(&todos, id).map_err(|error| Failure::Fail(error.into())))
            }
        })
        .handle_stream(move |_: WatchTodos, _| todos.changes().map(Ok))
        .build()
        .expect("every RPC has a handler")
}

/// A plain route: any `Fn(Request<Body>) -> impl Future<Output = Response<Body>>` is a handler.
async fn health(_: Request<Body>) -> Response<Body> {
    Response::new(Body::full("ok"))
}

/// Accepts TCP connections and serves RPC on each, as Effect's `layerProtocolSocketServer`.
/// A byte stream has no message boundaries, so it needs a framed serialization such as NDJSON.
async fn serve_tcp(server: RpcServer, listener: TcpListener) -> std::io::Result<()> {
    loop {
        let (stream, _) = listener.accept().await?;
        let socket = Socket::from_stream(stream);
        tokio::spawn(serve_socket(
            server.clone(),
            socket,
            RpcSerialization::Ndjson,
        ));
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let server = server(SubscriptionRef::new(Vec::new()));
    // Paths use Effect's router syntax, such as `/todos/:id`.
    let router = HttpRouter::new()
        .add(Method::GET, "/health", health)?
        .add(
            Method::GET,
            "/rpc",
            server.websocket_handler(RpcSerialization::Json),
        )?
        // Effect's `RpcClient.layerProtocolHttp` posts here.
        .add(
            Method::POST,
            "/rpc",
            server.http_handler(RpcSerialization::Json),
        )?;
    let http = HttpServer::bind("127.0.0.1:0").await?;
    let http_address = http.local_addr()?;
    let tcp = TcpListener::bind("127.0.0.1:0").await?;
    let tcp_address = tcp.local_addr()?;
    tokio::spawn(http.serve(router));
    tokio::spawn(serve_tcp(server.clone(), tcp));

    // The same calls from Rust, over each transport.
    let over_http: RpcClient<TodoRpcs> = RpcClient::http(
        &format!("http://{http_address}/rpc"),
        RpcSerialization::Json,
    )?;
    let over_tcp: RpcClient<TodoRpcs> = RpcClient::socket(
        Socket::from_stream(TcpStream::connect(tcp_address).await?),
        RpcSerialization::Ndjson,
    );
    let added = over_http
        .call(AddTodo {
            title: "Ship it".into(),
        })
        .await?;
    let found = over_tcp.call(GetTodo { id: added.id }).await?;
    println!("{} over TCP", found.title);
    server.shutdown().await;
    Ok(())
}
```

### An HttpApi contract

An `HttpApi` crosses like an RPC group: export it from the contracts package and `import!` it.
Rust serves it and calls it on Effect's wire: path params, query and headers as Effect's string
tree, JSON or URL-encoded payloads, byte streams, and each declared error at its status.

```ts
import { Schema } from "effect";
import { HttpApi, HttpApiEndpoint, HttpApiGroup, HttpApiSchema } from "effect/http-api";

export class Package extends Schema.Class<Package>("Package")({
  name: Schema.String,
  downloads: Schema.Int,
}) {}

export class PackageNotFound extends Schema.TaggedError<PackageNotFound>()(
  "PackageNotFound",
  {},
) {}

const Packages = HttpApiGroup.make("packages")
  .add(
    HttpApiEndpoint.get("getPackage", "/packages/:name", {
      params: { name: Schema.String },
      success: Package,
      // An empty 404: Rust's server sends it, and Rust's client decodes it, as Effect's do.
      error: PackageNotFound.pipe(
        HttpApiSchema.status(404),
        HttpApiSchema.asNoContent({ decode: () => new PackageNotFound() }),
      ),
    }),
  )
  .add(
    // A big file: sent as it is read, never held whole. As a payload, `maxBytes` caps it.
    HttpApiEndpoint.get("downloadArchive", "/packages/:name/archive", {
      params: { name: Schema.String },
      success: HttpApiSchema.StreamUint8Array(),
    }),
  )
  .add(
    HttpApiEndpoint.get("search", "/search", {
      query: { q: Schema.String, limit: Schema.optionalKey(Schema.Int) },
      success: Schema.Array(Package),
    }),
  );

export class CatalogApi extends HttpApi.make("catalog").add(Packages) {}
```

### Serving and calling an imported HttpApi

`import!` of an `HttpApi` brings a struct and a module named after it. The module holds a module
per group: a type per endpoint, a type per part it declares (`GetPackageParams`,
`SearchQuery`, ...), and a `Client` with a method per endpoint. A top-level group's endpoints
sit in the API's module itself, as they sit at the root of Effect's client.

`CatalogApi::api()` is what `HttpApiBuilder` serves, and `CatalogApi::client` calls it like
`HttpApiClient.make`. The `HttpClient` under it takes Effect's middleware: `map_request`,
`with_rate_limiter` and `retry_transient`.

```rust
use std::time::Duration;

use rsfx::http::http::HeaderValue;
use rsfx::http::http::header::USER_AGENT;
use rsfx::http::{HttpClient, HttpServer, RetryTransient, WithRateLimiter};
use rsfx::http_api::{
    Body, ByteStream, ClientError, HttpApiBuilder, HttpApiClient, Json, ServerRequest,
};
use rsfx::import;
use rsfx::persistence::RateLimiter;
use rsfx::schedule::Schedule;

import!({ CatalogApi, Package, PackageNotFound } from "@acme/contracts/catalog");

use catalog_api::packages::{
    DownloadArchive, DownloadArchiveParams, GetPackage, GetPackageParams, Search, SearchQuery,
};

fn packages() -> Vec<Package> {
    vec![Package {
        name: "rsfx".into(),
        downloads: 42,
    }]
}

async fn serve(server: HttpServer) -> std::io::Result<()> {
    let app = HttpApiBuilder::new(CatalogApi::api())
        // Each handler returns the endpoint's success or one of its declared errors.
        .handle(
            GetPackage,
            |request: ServerRequest<GetPackage>| async move {
                let name = request.params.name;
                let found = packages().into_iter().find(|package| package.name == name);
                found.map(Json).ok_or(PackageNotFound {})
            },
        )
        // A `StreamUint8Array` is a `Body`: a file would go out with `Body::stream`, chunk by chunk.
        .handle(DownloadArchive, |_| async move {
            Ok(ByteStream(Body::full("archive bytes")))
        })
        .handle(Search, |request: ServerRequest<Search>| async move {
            let SearchQuery { q, limit } = request.query;
            let mut found: Vec<Package> = packages()
                .into_iter()
                .filter(|package| package.name.contains(&q))
                .collect();
            found.truncate(limit.map_or(usize::MAX, |limit| limit as usize));
            Ok(Json(found))
        })
        // An endpoint without a handler fails here, not at the first request.
        .build()
        .expect("every endpoint has a handler");
    server.serve(app).await
}

/// `HttpClient.mapRequest`, `withRateLimiter` and `retryTransient`, in Effect's order: the retry
/// wraps the limiter, so each retry takes a token too.
fn http_client() -> HttpClient {
    HttpClient::new()
        .map_request(|mut request| {
            request
                .headers_mut()
                .insert(USER_AGENT, HeaderValue::from_static("acme/1.0"));
            request
        })
        .with_rate_limiter(WithRateLimiter {
            limiter: RateLimiter::memory(),
            key: "catalog".into(),
            limit: 300,
            window: Duration::from_secs(60),
            times: None,
        })
        .retry_transient(RetryTransient {
            times: Some(3),
            schedule: Schedule::exponential(Duration::from_millis(250)),
        })
}

#[tokio::main]
async fn main() -> std::io::Result<()> {
    let server = HttpServer::bind("127.0.0.1:0").await?;
    let url = format!("http://{}", server.local_addr()?);
    tokio::spawn(serve(server));

    let client = CatalogApi::client(HttpApiClient::with_http_client(url, http_client()));
    let found = client
        .packages
        .get_package(GetPackageParams {
            name: "rsfx".into(),
        })
        .await;
    assert_eq!(found.expect("found").downloads, 42);
    // A declared error is `ClientError::Failure`; a status the endpoint never declared, a body
    // that does not decode, or a transport error are the other variants.
    let missing = client
        .packages
        .get_package(GetPackageParams {
            name: "nope".into(),
        })
        .await;
    assert!(matches!(
        missing,
        Err(ClientError::Failure(PackageNotFound {}))
    ));
    // The client hands back the `Body` as it arrives; `chunk` reads it a piece at a time.
    let params = DownloadArchiveParams {
        name: "rsfx".into(),
    };
    let mut archive = client
        .packages
        .download_archive(params)
        .await
        .expect("found");
    let mut size = 0;
    while let Some(chunk) = archive.chunk().await {
        size += chunk.expect("read").len();
    }
    assert_eq!(size, "archive bytes".len());
    let query = SearchQuery {
        q: "rs".into(),
        limit: Some(10),
    };
    assert_eq!(
        client.packages.search(query).await.expect("searched").len(),
        1
    );
    Ok(())
}
```

### Calling an API that has no contract

`HttpClientRequest` builds a request, `HttpClient` sends it, and `http_client_response` reads
what comes back. Each fails with an `HttpClientError`, whose `reason` is Effect's: `Transport`,
`Encode`, `InvalidUrl`, `StatusCode`, `Decode` or `EmptyBody`.

```rust
use std::time::Duration;

use rsfx::http::http::{Method, Request, Response, StatusCode};
use rsfx::http::{
    Body, HttpClient, HttpClientError, HttpClientErrorReason, HttpClientRequest, HttpRouter,
    HttpServer, RetryTransient, UrlParams, http_client_response,
};
use rsfx::schedule::Schedule;
use serde::{Deserialize, Serialize};

#[derive(Debug, Serialize, Deserialize)]
struct Project {
    id: String,
    downloads: u64,
}

struct Projects {
    client: HttpClient,
    url: String,
}

impl Projects {
    fn new(url: String) -> Self {
        let client = HttpClient::new()
            // A redirect is a response like any other until you ask to follow it. A token or a
            // cookie does not follow one to another origin.
            .follow_redirects(10)
            // Any status but a 2xx is an error from here on.
            .filter_status_ok()
            .timeout(Duration::from_secs(10))
            // Outermost, so it sees those errors and retries the ones that may pass, such as a 503.
            .retry_transient(RetryTransient {
                times: Some(3),
                schedule: Schedule::exponential(Duration::from_millis(250)),
            });
        Self { client, url }
    }

    /// `None` when there is no such project.
    async fn find(&self, id: &str) -> Result<Option<Project>, HttpClientError> {
        let request = HttpClientRequest::get(&self.url)
            .append_url("/project")
            // Encoded for you, so an id cannot add a parameter of its own.
            .set_url_param("id", id)
            .accept_json()
            .build()?;
        match self.client.execute(request).await {
            Ok(response) => http_client_response::json(response).await.map(Some),
            Err(error) if error.status() == Some(StatusCode::NOT_FOUND) => Ok(None),
            Err(error) => Err(error),
        }
    }

    async fn add(&self, project: &Project) -> Result<(), HttpClientError> {
        let request = HttpClientRequest::post(format!("{}/project", self.url))
            .bearer_token("secret")
            .body_json(project)
            .build()?;
        self.client.execute(request).await?;
        Ok(())
    }
}

async fn get_project(request: Request<Body>) -> Response<Body> {
    let query = UrlParams::parse(request.uri().query().unwrap_or_default());
    match query.get_first("id") {
        Some("sodium & friends") => {
            let project = r#"{"id":"sodium & friends","downloads":42}"#;
            Response::new(Body::full(project))
        }
        _ => {
            let mut missing = Response::new(Body::empty());
            *missing.status_mut() = StatusCode::NOT_FOUND;
            missing
        }
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let router = HttpRouter::new().add(Method::GET, "/project", get_project)?;
    let server = HttpServer::bind("127.0.0.1:0").await?;
    let projects = Projects::new(format!("http://{}", server.local_addr()?));
    tokio::spawn(server.serve(router));

    let found = projects.find("sodium & friends").await?.expect("found");
    assert_eq!(found.downloads, 42);
    assert!(projects.find("nope").await?.is_none());

    // The server has no route to add one.
    let error = projects.add(&found).await.expect_err("refused");
    match &error.reason {
        // The response is still there, to read what the server says is wrong.
        HttpClientErrorReason::StatusCode(response) => assert_eq!(response.status(), 404),
        // `Display` leaves the signatures of signed URLs out, so an error is safe to log.
        _ => println!("{error}"),
    }
    Ok(())
}
```

### Serving files and taking uploads

`HttpStaticServer` serves a folder and nothing outside it. `Multipart` reads a form as it
arrives, so an upload is never whole in memory.

```rust
use rsfx::Scope;
use rsfx::file_system as fs;
use rsfx::http::http::header::CONTENT_TYPE;
use rsfx::http::http::{HeaderValue, Method, Request, Response, StatusCode};
use rsfx::http::multipart::Part;
use rsfx::http::{
    Body, HttpClient, HttpRouter, HttpServer, HttpStaticServer, Multipart, MultipartError,
    MultipartLimits, empty_response,
};

/// Reads each part as it comes. The short way is
/// `rsfx::scoped(|scope| async move { form.persisted(&scope).await })`: it writes the files to a
/// temporary folder that goes when the scope closes. A handler needs `scoped` for that, since a
/// client that leaves ends the handler before it could close a `Scope::new()` of its own.
async fn read_upload(request: Request<Body>) -> Result<u64, MultipartError> {
    let (parts, body) = request.into_parts();
    // Only fields have a limit by default. A server that strangers reach sets the rest.
    let limits = MultipartLimits {
        max_parts: Some(20),
        max_file_size: Some(64 * 1024 * 1024),
        max_total_size: Some(256 * 1024 * 1024),
        ..MultipartLimits::default()
    };
    let mut form = Multipart::new(&parts.headers, body, limits)?;
    let mut size = 0;
    while let Some(part) = form.next_part().await? {
        match part {
            Part::Field(field) => println!("{} is {}", field.key, field.value),
            // `file.name` is whatever the client sent: never make a path of it.
            Part::File(mut file) => {
                while let Some(chunk) = file.chunk().await? {
                    size += chunk.len() as u64;
                }
            }
        }
    }
    Ok(size)
}

async fn upload(request: Request<Body>) -> Response<Body> {
    match read_upload(request).await {
        Ok(size) => Response::new(Body::full(size.to_string())),
        // 413 over a limit, 400 for a body that is not multipart.
        Err(error) => empty_response(error.status()),
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let scope = Scope::new();
    let folder = fs::make_temp_directory_scoped(&scope, fs::TempOptions::default()).await?;
    fs::write_file_string(folder.join("index.html"), "<h1>Hello</h1>").await?;

    // Types, ETags, `304 Not Modified` and ranges come with it.
    let files = HttpStaticServer::new(&folder)?
        .prefix("/app")
        // Unknown pages get `index.html`, for an app that routes in the browser.
        .spa(true)
        .cache_control(HeaderValue::from_static("no-cache"));
    let router = HttpRouter::new().add(Method::GET, "/app/*", files)?.add(
        Method::POST,
        "/upload",
        upload,
    )?;
    let server = HttpServer::bind("127.0.0.1:0").await?;
    let url = format!("http://{}", server.local_addr()?);
    tokio::spawn(server.serve(router));

    let client = HttpClient::new();
    let page = Request::get(format!("{url}/app/")).body(Body::empty())?;
    let page = client.execute(page).await?;
    assert_eq!(page.headers()[CONTENT_TYPE], "text/html; charset=utf-8");

    let form = "--b\r\nContent-Disposition: form-data; name=\"icon\"; filename=\"a.png\"\r\n\r\n\
                pixels\r\n--b--\r\n";
    let upload = Request::post(format!("{url}/upload"))
        .header(CONTENT_TYPE, "multipart/form-data; boundary=b")
        .body(Body::full(form))?;
    let answer = client.execute(upload).await?;
    assert_eq!(answer.status(), StatusCode::OK);
    assert_eq!(answer.into_body().bytes().await.unwrap(), "6");
    scope.close().await;
    Ok(())
}
```

## Guides

Bigger topics have a guide of their own. Read the one for the task at hand.

- **[Databases with rsfx::sql](./ai-docs/src/80_guides/10_sql/LLMS.md)**: rsfx::sql on sqlx: queries, transactions that roll back on cancel, rows decoded through a schema, and Effect's migrations.
- **[Tauri apps with @rsfx/platform-tauri](./ai-docs/src/80_guides/20_platform-tauri/LLMS.md)**: The window as an Effect platform: setup and capabilities, TauriServices, the dev browser tab, windows and app events, and what is native or done in Rust.
- **[Durable workflows with rsfx::workflow](./ai-docs/src/80_guides/30_workflow/LLMS.md)**: Run an Effect workflow's steps in Rust, stored in SQLite, so a run a crash stops continues where it was.
