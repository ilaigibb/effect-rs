/**
 * @title Holding a live list in a Query
 *
 * A screen folds the changes into a map with `LiveMap.applyChange`, as Effect's stream queries
 * fold any pushed changes. It keeps the object of every row that did not change, so only the
 * changed rows' views are built again. Reconnecting starts from a fresh snapshot.
 */
import { LiveMap } from "@rsfx/effect";
import { Effect, Schema, Stream } from "effect";
import { RpcClient } from "effect/rpc";
import { Query } from "effect/ui";
import { Mod, ModRpcs } from "./02_mods.ts";

export class Mods extends Query.StreamService<Mods>()("mods/Mods", {
  success: Schema.ReadonlyMap(Schema.String, Mod),
}) {
  static readonly layer = this.toLayer(
    Effect.gen(function* () {
      const client = yield* RpcClient.make(ModRpcs);
      return () =>
        client.WatchMods().pipe(
          Stream.mapAccum(
            (): ReadonlyMap<string, Mod> => new Map(),
            (rows, change) => {
              const next = LiveMap.applyChange(rows, change, (mod) => mod.id);
              return [next, [next]] as const;
            },
          ),
          Stream.orDie,
        );
    }),
  );
}
