import { Schema } from "effect";
import { Rpc, RpcGroup } from "effect/rpc";
import { expect, it } from "vite-plus/test";
import { collectSchemas } from "../src/contracts.ts";

it("names a stream RPC's element and error schemas, and no error where it has none", () => {
  const group = RpcGroup.make(
    Rpc.make("Ticks", { success: Schema.Number, stream: true }),
    Rpc.make("Lines", { success: Schema.String, error: Schema.Boolean, stream: true }),
    Rpc.make("Get", { success: Schema.BigInt }),
  );
  const names = collectSchemas({ group }).map(({ name }) => name);
  expect(names.filter((name) => !name.endsWith(".payload"))).toEqual([
    "group.Ticks.streamSuccess",
    "group.Lines.streamSuccess",
    "group.Lines.streamError",
    "group.Get.success",
  ]);
});
