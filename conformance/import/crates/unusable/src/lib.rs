//! Names Rust cannot make: importing them compiles, and each use fails at its own line with why
//! and the fix. Each use sits behind a feature so `cargo check --features <case>` compiles one.
#![allow(dead_code, unused_imports)]

rsfx::import!({ NonBlank, Rename, slugify, TODO_DEFAULTS, IssueTags, OpenedAt, CheckedFallback, GuardedTags, FilteredRpcs, ClientMiddlewareRpcs, DefectRpcs, MixedRpcs, ClashingRpcs, TagRpcs, TaggingRpcs } from "@acme/contracts");

rsfx::import!({ TallyApi } from "@acme/contracts/shop");

use rsfx::rpc::{RpcClient, RpcServer, RpcServerBuilder};

/// `TaggingRpcs` holds `todos.tag` as `TodosTag`, though its own payload's `tag` field would take
/// that name.
fn tagging(builder: RpcServerBuilder<TaggingRpcs>) -> RpcServerBuilder<TaggingRpcs> {
    builder.include(|tag: RpcServerBuilder<TagRpcs>| tag)
}

#[cfg(feature = "filter")]
fn filter(_: NonBlank) {}

#[cfg(feature = "reference")]
fn reference(_: Rename) {}

#[cfg(feature = "function")]
fn function() -> String { slugify("Ship rsfx") }

#[cfg(feature = "constant")]
fn constant() { let _ = TODO_DEFAULTS; }

#[cfg(feature = "catch_decoding")]
fn catch_decoding(_: IssueTags) {}

#[cfg(feature = "decoding_default")]
fn decoding_default(_: OpenedAt) {}

#[cfg(feature = "checked_fallback")]
fn checked_fallback(_: CheckedFallback) {}

#[cfg(feature = "declaration")]
fn declaration(_: GuardedTags) {}

#[cfg(feature = "rpc_filter")]
fn rpc_filter(_: filtered_rpcs::TodosRename) {}

#[cfg(feature = "rpc_client_middleware")]
fn rpc_client_middleware(_: client_middleware_rpcs::TodosPing) {}

#[cfg(feature = "rpc_defect")]
fn rpc_defect(_: defect_rpcs::TodosPing) {}

#[cfg(feature = "rpc_handler")]
fn rpc_handler() { let _ = RpcServer::builder::<MixedRpcs>().handle(|mixed_rpcs::MixedRename(rename), _| async move { Ok(()) }); }

#[cfg(feature = "rpc_call")]
async fn rpc_call(client: RpcClient<MixedRpcs>) { let _ = client.call(mixed_rpcs::MixedRename(())).await; }

#[cfg(feature = "group_rpc")]
fn group_rpc(_: clashing_rpcs::TodosGet) {}

#[cfg(feature = "http_endpoint")]
fn http_endpoint(_: tally_api::counts::Bump) {}

#[cfg(feature = "http_serve")]
fn http_serve() { let _ = TallyApi::api(); }

rsfx::import!({ ClashingApi } from "@acme/contracts/shop");

/// What still works of an API whose names meet in Rust.
pub async fn clashing(http: rsfx::http_api::HttpApiClient) {
    let client = ClashingApi::client(http);
    let _ = client.ping().await;
    let _ = client.http.c().await;
    let _ = client.odd.fine().await;
}

#[cfg(feature = "http_clash")]
fn http_clash() { let _ = ClashingApi::api(); }
