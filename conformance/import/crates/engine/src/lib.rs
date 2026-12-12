//! The engine both hosts in crates/hosts serve. Its handlers are written once, for `EngineRpcs`,
//! and know nothing of the hosts or their middleware.

use futures_util::stream;
use rsfx::rpc::{Failure, RpcContext, RpcServerBuilder};
use rsfx::schema::DateTimeUtc;

rsfx::import!({ EngineRpcs, PresenceCard, RpcView } from "@acme/contracts/hosts");
rsfx::import!({ TodoLocked, TodoNotFound } from "@acme/contracts");

use engine_rpcs::{
    EngineInstall, EngineLocal, EnginePresence, EngineProgress, EngineRemote, EngineWhois,
};

pub const SEEDED: &str = "0f8fad5b-d9cb-469f-a165-70867728950e";
pub const LOCKED: &str = "11111111-1111-4111-8111-111111111111";
pub const NOBODY: &str = "00000000";

/// Every handler of `EngineRpcs`. A host passes it to `RpcServerBuilder::include`.
pub fn serve(builder: RpcServerBuilder<EngineRpcs>) -> RpcServerBuilder<EngineRpcs> {
    builder
        .handle(|EngineInstall { id }, _| async move {
            match id.0.to_string().as_str() {
                SEEDED => Ok(format!("installed {}", id.0)),
                LOCKED => Err(Failure::Fail(
                    TodoLocked {
                        id,
                        until: "tomorrow".into(),
                    }
                    .into(),
                )),
                _ => Err(Failure::Fail(TodoNotFound { id }.into())),
            }
        })
        .handle_stream(|EngineProgress { id }, _| {
            let steps = match id.0.to_string().as_str() {
                SEEDED => vec![Ok("downloading".to_string()), Ok("done".to_string())],
                _ => vec![
                    Ok("looking".to_string()),
                    Err(Failure::Fail(TodoNotFound { id }.into())),
                ],
            };
            stream::iter(steps)
        })
        .handle(|EnginePresence { user }, _| async move {
            Ok(PresenceCard {
                status: status(user),
                note: "online".into(),
                playing: catalog::GameVersion {
                    id: "1.21.4".into(),
                    stable: true,
                },
            })
        })
        // Nobody's id is not a `UserId` the schema takes, so it never leaves the server.
        .handle(|EngineWhois(user), _| async move {
            match user.0.as_str() {
                NOBODY => Ok(presence::UserId("nobody".into())),
                _ => Ok(user),
            }
        })
        .handle(|EngineRemote, context| async move { Ok(view(&context)) })
        .handle(|EngineLocal, context| async move { Ok(view(&context)) })
}

/// The contract's `UserStatus` is `presence`'s own Rust type: no conversion, no copy.
fn status(user_id: presence::UserId) -> presence::UserStatus {
    presence::UserStatus {
        user_id,
        profile_name: Some("Ann".into()),
        last_update: DateTimeUtc::from_timestamp_millis(1_796_983_200_000)
            .expect("a valid instant"),
    }
}

/// What the RPC is in the group that serves it, as Effect's handler reads `options.rpc`.
pub fn view(context: &RpcContext) -> RpcView {
    RpcView {
        remote: context.annotation_as("acme/Remote").unwrap_or(false),
        surface: context.annotation_as("acme/Surface"),
        middleware: context
            .rpc()
            .middleware
            .iter()
            .map(|key| key.to_string())
            .collect(),
    }
}
