import { Schema } from "effect";
import { describe, expect, it } from "vite-plus/test";
import { LiveMap } from "../src/index.ts";

interface Mod {
  readonly id: string;
  readonly enabled: boolean;
}

const idOf = (mod: Mod) => mod.id;
const apply = (rows: ReadonlyMap<string, Mod>, change: LiveMap.Change<Mod, string>) =>
  LiveMap.applyChange(rows, change, idOf);
const from = (...mods: ReadonlyArray<Mod>) => new Map(mods.map((mod) => [mod.id, mod]));

describe("applyChange", () => {
  it("replaces every row with a snapshot, keeping the objects of equal rows", () => {
    const a = { id: "a", enabled: true };
    const rows = from(a, { id: "b", enabled: true });
    const next = apply(rows, {
      _tag: "Snapshot",
      rows: [
        { id: "a", enabled: true },
        { id: "c", enabled: false },
      ],
    });
    expect([...next.keys()]).toEqual(["a", "c"]);
    expect(next.get("a")).toBe(a);
  });

  it("answers the same map for a snapshot or upsert that changes nothing", () => {
    const rows = from({ id: "a", enabled: true }, { id: "b", enabled: false });
    const snapshot = [
      { id: "a", enabled: true },
      { id: "b", enabled: false },
    ];
    expect(apply(rows, { _tag: "Snapshot", rows: snapshot })).toBe(rows);
    expect(apply(rows, { _tag: "Upsert", row: { id: "b", enabled: false } })).toBe(rows);
    expect(apply(rows, { _tag: "Remove", id: "z" })).toBe(rows);
    // The same rows in another order are another map.
    expect(apply(rows, { _tag: "Snapshot", rows: snapshot.toReversed() })).not.toBe(rows);
  });

  it("puts an upsert in its row's place and removes by id, leaving the others' objects", () => {
    const a = { id: "a", enabled: true };
    const rows = from(a, { id: "b", enabled: true });
    const upserted = apply(rows, { _tag: "Upsert", row: { id: "b", enabled: false } });
    expect([...upserted.values()]).toEqual([a, { id: "b", enabled: false }]);
    expect(upserted.get("a")).toBe(a);
    expect(rows.get("b")).toEqual({ id: "b", enabled: true });
    const removed = apply(upserted, { _tag: "Remove", id: "b" });
    expect([...removed.values()]).toEqual([a]);
  });

  it("answers the same map for a change that rewrites a row that is `undefined`", () => {
    const rows = new Map([["a", undefined]]);
    const idOf = () => "a";
    expect(LiveMap.applyChange(rows, { _tag: "Upsert", row: undefined }, idOf)).toBe(rows);
    expect(LiveMap.applyChange(rows, { _tag: "Snapshot", rows: [undefined] }, idOf)).toBe(rows);
  });
});

describe("Change", () => {
  it("crosses as Rust's MapChange does", () => {
    const Change = LiveMap.Change(Schema.Struct({ id: Schema.String }), Schema.String);
    const json = Schema.encodeSync(Schema.toCodecJson(Change));
    expect(json({ _tag: "Remove", id: "a" })).toEqual({ _tag: "Remove", id: "a" });
    expect(json({ _tag: "Snapshot", rows: [{ id: "a" }] })).toEqual({
      _tag: "Snapshot",
      rows: [{ id: "a" }],
    });
  });
});
