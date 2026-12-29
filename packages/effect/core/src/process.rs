//! `effect/process`: child processes that end with their [`Scope`](crate::Scope).
//!
//! A [`Command`] describes a process or a pipeline, and a [`ChildProcessSpawner`] starts it:
//! [`TokioChildProcessSpawner`] on this machine, or your own over any other process handle.
//!
//! ```ignore
//! use rsfx::process::{ChildProcessSpawner, Command, TokioChildProcessSpawner};
//!
//! let spawner = TokioChildProcessSpawner;
//! let commits = spawner
//!     .lines(&Command::make("git", ["log", "--oneline"]).pipe_to(Command::make("head", ["-5"])))
//!     .await?;
//! ```

mod child_process;
mod child_process_spawner;
pub mod command_line;
mod tokio_child_process_spawner;

pub use child_process::{
    Command, CommandInput, CommandOptions, CommandOutput, KillOptions, PipeFrom, PipeOptions,
    PipedCommand, Shell, Signal, StandardCommand,
};
pub use child_process_spawner::{
    ChildProcess, ChildProcessHandle, ChildProcessSpawner, ExitCode, ExitStatus, OutputOptions,
    ProcessId,
};
pub use command_line::Word;
pub use tokio_child_process_spawner::TokioChildProcessSpawner;

#[cfg(test)]
mod tests;
