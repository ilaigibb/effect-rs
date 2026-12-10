/**
 * @title Writing a contract in TypeScript
 *
 * A contract is plain Effect: a `Schema` or an `RpcGroup`, exported from a package. Nothing in it
 * is specific to rsfx. This one is the `./todos` export of the `@acme/contracts` package, and
 * the examples below import it.
 */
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
