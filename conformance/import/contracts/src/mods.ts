// A keyed live list: every row once, then one change at a time, as `rsfx::LiveMap` serves it. Its
// Rust half is crates/mods, which also proves `LiveMap.Change` imports as `rsfx::MapChange`;
// mods.test.ts follows it from an Effect UI `Query`.
import { LiveMap } from "@rsfx/effect";
import * as Schema from "effect/Schema";
import * as Rpc from "effect/rpc/Rpc";
import * as RpcGroup from "effect/rpc/RpcGroup";

export class Mod extends Schema.Class<Mod>("Mod")({
  id: Schema.String,
  name: Schema.String,
  enabled: Schema.Boolean,
}) {}

export const ModChange = LiveMap.Change(Mod, Schema.String);

export const ModRpcs = RpcGroup.make(
  Rpc.make("mods.watch", { success: ModChange, stream: true }),
  // The same change, written out where it is used.
  Rpc.make("mods.watchInline", { success: LiveMap.Change(Mod, Schema.String), stream: true }),
  Rpc.make("mods.put", { payload: { mod: Mod } }),
  Rpc.make("mods.remove", { payload: { id: Schema.String } }),
);
