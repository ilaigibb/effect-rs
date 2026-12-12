// The testing kit's service: work that runs on the clock, and work that runs in the background.
// Its Rust half is crates/ticker; testing.test.ts drives both.
import * as Schema from "effect/Schema";
import * as Rpc from "effect/rpc/Rpc";
import * as RpcGroup from "effect/rpc/RpcGroup";

export const TickerName = Schema.String;

export const TickerRpcs = RpcGroup.make(
  // Sleeps `millis` on the clock, then answers the clock's time.
  Rpc.make("ticker.delay", { payload: { millis: Schema.Finite }, success: Schema.Finite }),
  // Ticks once a second on the clock, in the background, recording each tick.
  Rpc.make("ticker.start"),
  // Records `later` after work that takes real time, as a database call does, then answers.
  Rpc.make("ticker.later"),
  // What was recorded so far.
  Rpc.make("ticker.log", { success: Schema.Array(Schema.String) }),
  // Each record from now on.
  Rpc.make("ticker.records", { payload: Schema.Struct({}), success: Schema.String, stream: true }),
);
