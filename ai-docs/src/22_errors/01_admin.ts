/**
 * @title A contract with middleware
 *
 * The `./admin` export of `@acme/contracts`. `AdminAuth` can reject any call with
 * `Unauthorized`, so Effect's `Rpc.exitSchema` adds it to every RPC's errors, and so does rsfx.
 */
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
