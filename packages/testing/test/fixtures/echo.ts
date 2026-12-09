import { Schema } from "effect";
import { Rpc, RpcGroup } from "effect/rpc";

/** What the stand-in program serves. `echo("exit")` makes it exit with code 4. */
export class Echo extends RpcGroup.make(
  Rpc.make("echo", { payload: { text: Schema.String }, success: Schema.String }),
  Rpc.make("pid", { success: Schema.Number }),
) {}
