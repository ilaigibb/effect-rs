//! Names Rust cannot make: importing them compiles, and each use fails at its own line with why
//! and the fix. Each use sits behind a feature so `cargo check --features <case>` compiles one.
#![allow(dead_code, unused_imports)]

rsfx::import!({ NonBlank, Rename, slugify, TODO_DEFAULTS, IssueTags, OpenedAt, GuardedTags, FilteredRpcs, ClientMiddlewareRpcs, DefectRpcs, MixedRpcs, ClashingRpcs } from "@acme/contracts");

use rsfx_rpc::{RpcClient, RpcServer};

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

#[cfg(feature = "group")]
fn group() -> RpcServer { RpcServer::builder::<ClashingRpcs>().build().unwrap() }

#[cfg(feature = "group_rpc")]
fn group_rpc(_: clashing_rpcs::TodosGet) {}
