// One engine served by two hosts, as Amberite's App and Core serve one engine. Each host's group
// merges the engine's RPCs with its own and adds middleware of its own, so the engine's RPCs are
// shared and only their middleware errors differ.
import * as Schema from "effect/Schema";
import * as Rpc from "effect/rpc/Rpc";
import * as RpcGroup from "effect/rpc/RpcGroup";
import * as RpcMiddleware from "effect/rpc/RpcMiddleware";
import { TodoId } from "./ids.ts";
import { TodoLocked, Unauthorized } from "./rpc.ts";
import { TodoNotFound } from "./todos.ts";

export class SessionExpired extends Schema.TaggedError<SessionExpired>()("SessionExpired", {
  since: Schema.String,
}) {}

export class CoreAuth extends RpcMiddleware.Service<CoreAuth>()("acme/CoreAuth", {
  error: Unauthorized,
}) {}

export class DesktopSession extends RpcMiddleware.Service<DesktopSession>()(
  "acme/DesktopSession",
  { error: SessionExpired },
) {}

export const EngineRpcs = RpcGroup.make(
  Rpc.make("engine.install", {
    payload: { id: TodoId },
    success: Schema.String,
    error: Schema.Union([TodoNotFound, TodoLocked]),
  }),
  Rpc.make("engine.progress", {
    payload: { id: TodoId },
    success: Schema.String,
    error: TodoNotFound,
    stream: true,
  }),
);

export const CoreRpcs = EngineRpcs.merge(
  RpcGroup.make(Rpc.make("core.status", { success: Schema.String })),
).middleware(CoreAuth);

export const DesktopRpcs = EngineRpcs.merge(RpcGroup.make(Rpc.make("desktop.focus"))).middleware(
  DesktopSession,
);
