// One engine served by two hosts, as Amberite's App and Core serve one engine. Each host's group
// merges the engine's RPCs with its own and adds middleware of its own, so the engine's RPCs are
// shared and only their middleware errors differ. The engine also answers with types whose home
// is Rust, from two crates (`./presence.ts`, `./catalog.ts`), as Amberite's engine answers with
// Modrinth's.
import * as Schema from "effect/Schema";
import * as Rpc from "effect/rpc/Rpc";
import * as RpcGroup from "effect/rpc/RpcGroup";
import * as RpcMiddleware from "effect/rpc/RpcMiddleware";
import { GameVersion } from "./catalog.ts";
import { TodoId } from "./ids.ts";
import { UserId, UserStatus } from "./presence.ts";
import { TodoLocked, Unauthorized } from "./rpc.ts";
import { TodoNotFound } from "./todos.ts";

export class SessionExpired extends Schema.TaggedError<SessionExpired>()("SessionExpired", {
  since: Schema.String,
}) {}

/**
 * A contract that holds Rust types of two crates: Rust uses `presence::UserStatus` and
 * `catalog::GameVersion` in it, not copies.
 */
export const PresenceCard = Schema.Struct({
  status: UserStatus,
  note: Schema.String,
  playing: GameVersion,
});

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
  Rpc.make("engine.presence", {
    payload: { user: UserId },
    success: PresenceCard,
  }),
  Rpc.make("engine.whois", { payload: UserId, success: UserId }),
);

export const CoreRpcs = EngineRpcs.merge(
  RpcGroup.make(Rpc.make("core.status", { success: Schema.String })),
).middleware(CoreAuth);

export const DesktopRpcs = EngineRpcs.merge(RpcGroup.make(Rpc.make("desktop.focus"))).middleware(
  DesktopSession,
);
