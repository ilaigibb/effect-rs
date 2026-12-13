//! @title Serving a live list from Rust
//!
//! `rsfx::LiveMap` keeps the rows and streams their changes: each reader gets a snapshot, then
//! every change in order. A reader that falls more than its buffer behind gets one fresh snapshot
//! instead of the changes it missed, so a slow screen never holds the server's memory. When the
//! rows come from somewhere you read in full, such as a database, `sync` publishes only the rows
//! that differ from what the map holds.
use futures_util::StreamExt;
use rsfx::rpc::{RpcClient, RpcServer};
use rsfx::{LiveMap, MapChange, import};

import!({ Mod, ModRpcs } from "@acme/contracts/mods");

use mod_rpcs::*;

fn server(mods: LiveMap<String, Mod>) -> RpcServer {
    RpcServer::builder::<ModRpcs>()
        .handle_stream({
            let mods = mods.clone();
            move |_: WatchMods, _| mods.changes().map(Ok)
        })
        .handle(move |SetEnabled { id, enabled }, _| {
            // `update` changes one row and publishes it as an `Upsert`, under the map's lock.
            mods.update(&id, |row| row.enabled = enabled);
            async { Ok(()) }
        })
        .build()
        .expect("every RPC has a handler")
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mods = LiveMap::new(|row: &Mod| row.id.clone());
    mods.upsert(Mod {
        id: "sodium".into(),
        name: "Sodium".into(),
        enabled: true,
    });
    let client = RpcClient::<ModRpcs>::memory(&server(mods.clone()));
    let mut changes = client.stream(WatchMods {});
    if let Some(Ok(MapChange::Snapshot { rows })) = changes.next().await {
        println!("{} mods", rows.len());
    }
    let disable = SetEnabled {
        id: "sodium".into(),
        enabled: false,
    };
    client.call(disable).await?;
    println!("{:?}", changes.next().await);
    // A full read of the rows: only the new one is published, as one `Upsert`.
    let mut read = mods.rows();
    read.push(Mod {
        id: "lithium".into(),
        name: "Lithium".into(),
        enabled: true,
    });
    mods.sync(read);
    println!("{:?}", changes.next().await);
    Ok(())
}
