// Imported only by crates/strict, so its Rust code lives there, under that crate's strict lints.
import * as Schema from "effect/Schema";
import * as Rpc from "effect/rpc/Rpc";
import * as RpcGroup from "effect/rpc/RpcGroup";
import { GameVersion } from "catalog";

export const Release = Schema.Struct({ version: GameVersion, notes: Schema.String });

export const ReleaseRpcs = RpcGroup.make(Rpc.make("release.latest", { success: Release }));

// Its RPC is `ReleaseRpcs`'s, so its module re-exports it.
export const StrictRpcs = ReleaseRpcs.merge(RpcGroup.make(Rpc.make("release.ping")));
