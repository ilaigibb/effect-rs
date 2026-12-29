//! @title Running programs with ChildProcessSpawner
//!
//! A service that runs `git`. It takes the spawner as a trait object, so a test can give it one
//! that starts nothing.
use std::sync::Arc;
use std::time::Duration;

use rsfx::process::{ChildProcessSpawner, Command, CommandOutput, TokioChildProcessSpawner};
use rsfx::{PlatformError, scoped};
use tokio::io::{AsyncBufReadExt, BufReader};

struct GitService {
    spawner: Arc<dyn ChildProcessSpawner>,
}

impl GitService {
    /// Runs to the end and answers stdout, whatever the exit code: `spawn` when it matters. No
    /// shell reads the arguments.
    async fn latest_subjects(&self) -> Result<Vec<String>, PlatformError> {
        let command = Command::make("git", ["rev-list", "--max-count=5", "HEAD"])
            .pipe_to(Command::make(
                "git",
                ["log", "--no-walk", "--format=%s", "--stdin"],
            ))
            // `env` alone would replace the environment, `PATH` included.
            .env([("GIT_PAGER", "cat")])
            .extend_env(true);
        self.spawner.lines(&command).await
    }

    /// Reads the output while the process runs.
    async fn clone_repo(&self, url: &str) -> Result<bool, PlatformError> {
        let command = Command::make("git", ["clone", "--progress", url])
            // A pipe nobody reads blocks the process once it is full.
            .stdout(CommandOutput::Ignore)
            // SIGTERM first, then SIGKILL if it is still there.
            .force_kill_after(Duration::from_secs(5));
        // The process never outlives the scope, however this future ends.
        scoped(|scope| async move {
            let mut handle = self.spawner.spawn(&command, &scope).await?;
            if let Some(stderr) = handle.stderr.take() {
                let mut lines = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    println!("{line}");
                }
            }
            Ok(handle.exit_code().await? == 0)
        })
        .await
    }
}

#[tokio::main]
async fn main() -> Result<(), PlatformError> {
    let git = GitService {
        spawner: Arc::new(TokioChildProcessSpawner),
    };
    println!("{:?}", git.latest_subjects().await?);
    git.clone_repo("https://github.com/ilaigibb/effect-rs")
        .await?;
    Ok(())
}
