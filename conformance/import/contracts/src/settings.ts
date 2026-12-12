// Settings a Rust program keeps in SQLite and a screen watches: the section now, then the section
// after each write, served from `sql.reactive`. Its Rust half is crates/reactive; reactive.test.ts
// holds it in an Effect UI `Query`.
import * as Schema from "effect/Schema";
import * as Rpc from "effect/rpc/Rpc";
import * as RpcGroup from "effect/rpc/RpcGroup";

export const SettingsRpcs = RpcGroup.make(
  Rpc.make("settings.watch", {
    payload: { section: Schema.String },
    success: Schema.String,
    stream: true,
  }),
  Rpc.make("settings.set", { payload: { section: Schema.String, value: Schema.String } }),
);
