//! Imports that must fail at the import line, with a message that names the fix. Each sits behind
//! a feature so `cargo check --features <case>` compiles exactly one.

#[cfg(feature = "unknown_name")]
rsfx::import!({ Todos } from "@acme/contracts/todos");

#[cfg(feature = "filter")]
rsfx::import!({ NonBlank } from "@acme/contracts/todos");

#[cfg(feature = "function")]
rsfx::import!({ slugify } from "@acme/contracts/todos");

#[cfg(feature = "rpc_group")]
rsfx::import!({ TodoRpcs } from "@acme/contracts/todos");

#[cfg(feature = "unknown_subpath")]
rsfx::import!({ User } from "@acme/contracts/users");

#[cfg(feature = "not_configured")]
rsfx::import!({ Schema } from "effect");

#[cfg(feature = "unresolvable")]
rsfx::import!({ Thing } from "@acme/nope");

#[cfg(feature = "missing_file")]
rsfx::import!({ Todo } from "../../contracts/src/nope.ts");

#[cfg(feature = "not_reached")]
rsfx::import!({ Draft } from "../../contracts/scratch.ts");
