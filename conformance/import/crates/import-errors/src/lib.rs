//! Imports that must fail at the import line, with a message that names the fix: each is a typo,
//! a name or path that does not exist, an export whose Rust name another export takes, or a
//! contract holding Rust types of a crate this one does not depend on. Each sits behind a feature so
//! `cargo check --features <case>` compiles exactly one.

#[cfg(feature = "unknown_name")]
rsfx::import!({ Todos } from "@acme/contracts/todos");

#[cfg(feature = "unknown_subpath")]
rsfx::import!({ User } from "@acme/contracts/users");

#[cfg(feature = "no_typescript")]
rsfx::import!({ Schema } from "effect");

#[cfg(feature = "unresolvable")]
rsfx::import!({ Thing } from "@acme/nope");

#[cfg(feature = "missing_file")]
rsfx::import!({ Todo } from "../../contracts/src/nope.ts");

#[cfg(feature = "not_reached")]
rsfx::import!({ Draft } from "../../contracts/scratch.ts");

#[cfg(feature = "missing_home")]
rsfx::import!({ PresenceCard } from "@acme/contracts/hosts");

#[cfg(feature = "name_clash")]
rsfx::import!({ gate } from "@acme/contracts/hosts");
