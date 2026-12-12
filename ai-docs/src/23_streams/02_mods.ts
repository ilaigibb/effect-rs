/**
 * @title A live list contract
 *
 * `LiveMap.Change(Row, Id)` from `@rsfx/effect` is the change a keyed list streams: a `Snapshot`
 * of every row, then an `Upsert` or `Remove` per change. Rust imports it as
 * `rsfx::MapChange<Row, Id>`, so no conversion is written per list.
 */
import { LiveMap } from "@rsfx/effect";
import { Schema } from "effect";
import { Rpc, RpcGroup } from "effect/rpc";

export class Mod extends Schema.Class<Mod>("Mod")({
  id: Schema.String,
  name: Schema.String,
  enabled: Schema.Boolean,
}) {}

export const ModRpcs = RpcGroup.make(
  // Rust: `type Success = rsfx::MapChange<Mod, String>`.
  Rpc.make("WatchMods", { success: LiveMap.Change(Mod, Schema.String), stream: true }),
  Rpc.make("SetEnabled", { payload: { id: Schema.String, enabled: Schema.Boolean } }),
);
