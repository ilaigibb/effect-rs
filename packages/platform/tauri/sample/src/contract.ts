// The sample app's own contract. Rust imports it with `import!` (src-tauri/src/main.rs).
import { Schema } from "effect";
import { Rpc, RpcGroup } from "effect/rpc";

export const SampleRpcs = RpcGroup.make(
  Rpc.make("Greet", { payload: { name: Schema.String }, success: Schema.String }),
  Rpc.make("Ticks", { success: Schema.Number, stream: true }),
  /** The path of an image the app ships, for the page to show through the file protocol. */
  Rpc.make("Logo", { success: Schema.String }),
);
