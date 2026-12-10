/**
 * @title Calling the Rust server from Effect
 *
 * Nothing changes on the Effect side: a Rust server is an Effect RPC server. Build the client
 * exactly as for a TypeScript one, here as a service other code depends on.
 */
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
