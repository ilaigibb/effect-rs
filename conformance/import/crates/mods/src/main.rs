//! Serves the TypeScript `ModRpcs` from an `rsfx::LiveMap`, for mods.test.ts.

use futures_util::StreamExt;
use rsfx::http::http::Method;
use rsfx::http::{HttpRouter, HttpServer};
use rsfx::rpc::{Rpc, RpcSerialization, RpcServer};
use rsfx::{LiveMap, MapChange, import};

import!({ Mod, ModChange, ModRpcs } from "@acme/contracts");

use mod_rpcs::*;

/// `LiveMap.Change(Mod, Schema.String)` imports as `MapChange<Mod, String>`, exported or not.
fn _imports_as_map_change(
    exported: ModChange,
    inline: <ModsWatchInline as Rpc>::Success,
) -> [MapChange<Mod, String>; 2] {
    [exported, inline]
}

fn server() -> RpcServer {
    let mods = LiveMap::new(|row: &Mod| row.id.clone());
    RpcServer::builder::<ModRpcs>()
        .handle_stream({
            let mods = mods.clone();
            move |_: ModsWatch, _| mods.changes().map(Ok)
        })
        .handle_stream({
            let mods = mods.clone();
            move |_: ModsWatchInline, _| mods.changes().map(Ok)
        })
        .handle({
            let mods = mods.clone();
            move |ModsPut { r#mod }, _| {
                mods.upsert(r#mod);
                async { Ok(()) }
            }
        })
        .handle(move |ModsRemove { id }, _| {
            mods.remove(&id);
            async { Ok(()) }
        })
        .build()
        .expect("every RPC has a handler")
}

#[tokio::main]
async fn main() -> std::io::Result<()> {
    let server = server();
    let router = HttpRouter::new()
        .add(
            Method::GET,
            "/rpc",
            server.websocket_handler(RpcSerialization::Json),
        )
        .expect("a valid route");
    tokio::select! {
        served = HttpServer::bind("127.0.0.1:0").await?.serve(router) => served?,
        () = rsfx::shutdown_signal() => {}
    }
    server.shutdown().await;
    Ok(())
}
