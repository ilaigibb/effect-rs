//! The sample app's Rust: its own RPC group, imported from TypeScript, served to the page by the
//! rsfx plugin next to the platform's services. No Tauri command and no `invoke` anywhere.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::time::Duration;

use futures_util::stream;
use rsfx::import;
use rsfx::rpc::{RpcContext, RpcServer};
use rsfx_platform_tauri::CallerWindow;

import!({ SampleRpcs } from "@rsfx/platform-tauri-sample/contract");

use sample_rpcs::*;

fn main() {
    let server = RpcServer::builder::<SampleRpcs>()
        .handle(|Greet { name }, context: RpcContext| async move {
            let from = match context.client().get::<CallerWindow>() {
                Some(CallerWindow(label)) => format!("the window {label}"),
                None => "a browser tab".to_owned(),
            };
            Ok(format!(
                "Hello, {name}, from Rust, which knows you are {from}."
            ))
        })
        .handle_stream(|_: Ticks, _| {
            stream::unfold(0.0, |tick| async move {
                tokio::time::sleep(Duration::from_secs(1)).await;
                Some((Ok(TicksSuccess(tick + 1.0)), tick + 1.0))
            })
        })
        .handle(|_: Logo, _| async {
            let logo = concat!(env!("CARGO_MANIFEST_DIR"), "/icons/icon.png");
            Ok(logo.to_owned())
        })
        .build()
        .expect("a handler for each of SampleRpcs");
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(rsfx_platform_tauri::init(server))
        .run(tauri::generate_context!())
        .expect("the sample app runs");
}
