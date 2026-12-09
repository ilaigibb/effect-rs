// A live list: the list now, then the list after each change, as `SubscriptionRef.changes`
// streams it to an Effect UI `Subscription`. Its Rust half is crates/live; live.test.ts drives both.
import * as Schema from "effect/Schema";
import * as Rpc from "effect/rpc/Rpc";
import * as RpcGroup from "effect/rpc/RpcGroup";

export const LiveRpcs = RpcGroup.make(
  Rpc.make("live.todos", { success: Schema.Array(Schema.String), stream: true }),
  Rpc.make("live.add", { payload: { text: Schema.String } }),
  // How many `live.todos` streams the server is still serving.
  Rpc.make("live.watching", { success: Schema.Int }),
);
