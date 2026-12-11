//! The engine both hosts in crates/hosts serve. Its handlers are written once, for `EngineRpcs`,
//! and know nothing of the hosts or their middleware.

use futures_util::stream;
use rsfx::rpc::RpcServerBuilder;

rsfx::import!({ EngineRpcs } from "@acme/contracts/hosts");
rsfx::import!({ TodoLocked, TodoNotFound } from "@acme/contracts");

use engine_rpcs::{EngineInstall, EngineProgress};

pub const SEEDED: &str = "0f8fad5b-d9cb-469f-a165-70867728950e";
pub const LOCKED: &str = "11111111-1111-4111-8111-111111111111";

/// Every handler of `EngineRpcs`. A host passes it to `RpcServerBuilder::include`.
pub fn serve(builder: RpcServerBuilder<EngineRpcs>) -> RpcServerBuilder<EngineRpcs> {
    builder
        .handle(|EngineInstall { id }, _| async move {
            match id.0.as_str() {
                SEEDED => Ok(format!("installed {}", id.0)),
                LOCKED => Err(TodoLocked {
                    id,
                    until: "tomorrow".into(),
                }
                .into()),
                _ => Err(TodoNotFound { id }.into()),
            }
        })
        .handle_stream(|EngineProgress { id }, _| {
            let steps = match id.0.as_str() {
                SEEDED => vec![Ok("downloading".to_string()), Ok("done".to_string())],
                _ => vec![Ok("looking".to_string()), Err(TodoNotFound { id })],
            };
            stream::iter(steps)
        })
}
