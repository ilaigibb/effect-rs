//! The services with no Tauri in them: files on std, HTTP on reqwest. Each takes what it needs
//! as arguments, so the RPC server wires them to a connection and the custom protocol reuses
//! the file server.

pub mod file_server;
pub mod file_system;
pub mod http_client;
