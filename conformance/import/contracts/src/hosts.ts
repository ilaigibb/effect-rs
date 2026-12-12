// One engine served by two hosts, as Amberite's App and Core serve one engine. Each host's group
// merges the engine's RPCs with its own and adds middleware and annotations of its own, so the
// engine's RPCs are shared and only their middleware and annotations differ. The engine also
// answers with types whose home is Rust, from two crates (`./presence.ts`, `./catalog.ts`), as
// Amberite's engine answers with Modrinth's.
import * as Context from "effect/Context";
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

export class AuditDenied extends Schema.TaggedError<AuditDenied>()("AuditDenied", {
  reason: Schema.String,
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

/** Whether an RPC may be called from another machine, as Amberite marks its engine's RPCs. */
export const Remote = Context.Reference<boolean>("acme/Remote", { defaultValue: () => false });

/** Which host serves a group's copy of an RPC. */
export class Surface extends Context.Service<Surface, string>()("acme/Surface") {}

/** What a server sees of the RPC it answers: its annotations and middleware keys there. */
export const RpcView = Schema.Struct({
  remote: Schema.Boolean,
  surface: Schema.NullOr(Schema.String),
  middleware: Schema.Array(Schema.String),
});

export class CoreAuth extends RpcMiddleware.Service<CoreAuth>()("acme/CoreAuth", {
  error: Unauthorized,
}) {}

export class DesktopSession extends RpcMiddleware.Service<DesktopSession>()(
  "acme/DesktopSession",
  { error: SessionExpired },
) {}

/** A middleware of one RPC, which runs inside its group's middleware. */
export class Audited extends RpcMiddleware.Service<Audited>()("acme/Audited", {
  error: AuditDenied,
}) {}

// Middleware Rust cannot name: each fails at its own import, and the rest of this file still
// imports. `Gate` and `gate` both need the Rust name `Gate`, and `Self` is a Rust keyword.
export const Gate = Schema.Struct({ open: Schema.Boolean });
export class gate extends RpcMiddleware.Service<gate>()("acme/gate") {}
export class Self extends RpcMiddleware.Service<Self>()("acme/Self") {}

/** A key with a line break, which the generated Rust keeps whole. */
export class Multiline extends RpcMiddleware.Service<Multiline>()("acme/multi\nline") {}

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
  Rpc.make("engine.remote", { success: RpcView }).annotate(Remote, true),
  Rpc.make("engine.local", { success: RpcView }),
);

export const CoreRpcs = EngineRpcs.merge(
  RpcGroup.make(
    Rpc.make("core.status", { success: Schema.String }),
    Rpc.make("core.audit", { success: RpcView }).middleware(Audited),
  ),
)
  .middleware(CoreAuth)
  .annotateRpcs(Surface, "core");

export const DesktopRpcs = EngineRpcs.merge(RpcGroup.make(Rpc.make("desktop.focus")))
  .middleware(DesktopSession)
  .annotateRpcs(Surface, "desktop");
