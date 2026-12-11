/**
 * @title A group merged into others
 *
 * The `./hosts` export of `@acme/contracts`. One engine runs in two hosts, a server and a desktop
 * app. Each host's group merges the engine's RPCs with its own and adds its own middleware.
 */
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
