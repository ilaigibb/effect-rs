use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_core::future::BoxFuture;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::watch;

use super::*;
use crate::platform_error::Reason;
use crate::{PlatformError, Redacted, Scope, SystemErrorTag};

#[cfg(windows)]
mod windows;

const SPAWNER: TokioChildProcessSpawner = TokioChildProcessSpawner;

/// A script for the shell of the platform the test runs on.
fn script(unix: &str, windows: &str) -> Command {
    Command::make(if cfg!(windows) { windows } else { unix }, [""; 0]).shell(Shell::System)
}

/// A shell whose own child holds its stdout, for longer than any test waits.
fn long_running() -> Command {
    script("echo started; sleep 60; true", "ping -n 60 127.0.0.1")
}

/// Waits until the child of [`long_running`] runs on Windows: `taskkill` misses one that starts
/// while it kills.
async fn wait_for_output(handle: &mut ChildProcessHandle) {
    let stdout = handle.stdout.as_mut().unwrap();
    stdout.read_u8().await.unwrap();
}

/// Waits until nothing holds the pipe, which shows the whole tree is gone.
async fn wait_for_end_of_output(handle: &mut ChildProcessHandle) {
    let mut stdout = handle.stdout.take().unwrap();
    let mut rest = Vec::new();
    let end = tokio::time::timeout(Duration::from_secs(20), stdout.read_to_end(&mut rest));
    end.await.expect("the output ends").unwrap();
}

#[tokio::test]
async fn exit_code_is_the_process_s_and_its_output_is_drained() {
    let command = script(
        "i=0; while [ $i -lt 20000 ]; do echo 0123456789; i=$((i+1)); done; exit 3",
        "(for /l %i in (1,1,20000) do @echo 0123456789) & exit 3",
    );
    assert_eq!(SPAWNER.exit_code(&command).await.unwrap(), 3);
}

#[tokio::test]
async fn a_pipeline_answers_the_last_command_s_lines() {
    let sorted = script("echo b; echo a", "echo b& echo a").pipe_to(Command::make("sort", [""; 0]));
    let lines = SPAWNER.lines(&sorted).await.unwrap();
    assert_eq!(lines, ["a", "b"]);

    let stderr = script("echo out; echo err >&2", "echo out& echo err>&2").pipe_to_with(
        Command::make("sort", [""; 0]),
        PipeOptions {
            from: PipeFrom::Stderr,
        },
    );
    assert_eq!(SPAWNER.lines(&stderr).await.unwrap(), ["err"]);
}

#[tokio::test]
async fn stdin_is_written_until_it_is_dropped() {
    let scope = Scope::new();
    let sort = Command::make("sort", [""; 0]);
    let mut handle = SPAWNER.spawn(&sort, &scope).await.unwrap();
    let mut stdin = handle.stdin.take().unwrap();
    // More than a pipe holds.
    let lines: String = (0..20_000).rev().map(|n| format!("{n:05}\n")).collect();
    stdin.write_all(lines.as_bytes()).await.unwrap();
    drop(stdin);
    let mut sorted = String::new();
    let mut stdout = handle.stdout.take().unwrap();
    stdout.read_to_string(&mut sorted).await.unwrap();
    let sorted: Vec<&str> = sorted.lines().collect();
    assert_eq!(sorted.len(), 20_000);
    assert_eq!((sorted[0], sorted[19_999]), ("00000", "19999"));
    assert_eq!(handle.exit_code().await.unwrap(), 0);
}

#[tokio::test]
async fn stderr_is_included_only_when_asked() {
    let command = script("echo out; echo err >&2", "echo out& echo err>&2");
    assert_eq!(SPAWNER.lines(&command).await.unwrap(), ["out"]);
    let options = OutputOptions {
        include_stderr: true,
    };
    let mut both = SPAWNER.lines_with(&command, options).await.unwrap();
    both.sort();
    assert_eq!(both, ["err", "out"]);
}

#[test]
fn lines_split_as_effect_s() {
    let lines = child_process_spawner::split_lines("a\r\nb\rc\n\nd");
    assert_eq!(lines, ["a", "b", "c", "", "d"]);
    assert_eq!(child_process_spawner::split_lines("a\n"), ["a"]);
}

#[tokio::test]
async fn env_replaces_ours_unless_it_extends_it() {
    // Cargo sets it for every test.
    let print = script(
        "echo \"$SECRET,$CARGO_MANIFEST_DIR\"",
        "echo %SECRET%,%CARGO_MANIFEST_DIR%",
    )
    .env([("SECRET", Redacted::new("hunter2".to_owned()))]);
    assert!(!format!("{print:?}").contains("hunter2"));

    let replaced = SPAWNER.lines(&print).await.unwrap();
    let missing = if cfg!(windows) {
        "%CARGO_MANIFEST_DIR%"
    } else {
        ""
    };
    assert_eq!(replaced, [format!("hunter2,{missing}")]);

    let extended = SPAWNER.lines(&print.extend_env(true)).await.unwrap();
    let ours = std::env::var("CARGO_MANIFEST_DIR").unwrap();
    assert_eq!(extended, [format!("hunter2,{ours}")]);
}

#[tokio::test]
async fn cwd_is_the_child_s_and_must_exist() {
    let cwd = std::fs::canonicalize(std::env::temp_dir()).unwrap();
    let print = script("pwd -P", "cd").cwd(&cwd);
    let printed = SPAWNER.lines(&print).await.unwrap().remove(0);
    assert_eq!(std::fs::canonicalize(printed).unwrap(), cwd);

    let error = SPAWNER
        .exit_code(&print.cwd(cwd.join("rsfx-missing")))
        .await;
    let error = error.unwrap_err();
    assert_eq!(error.tag(), Some(SystemErrorTag::NotFound));
    assert!(error.to_string().contains("rsfx-missing"), "{error}");
}

#[tokio::test]
async fn spawn_errors_are_typed_and_hide_secrets() {
    let secret = Redacted::new("hunter2".to_owned());
    let missing = Command::make("rsfx-no-such-program", [secret]);
    let error = SPAWNER.exit_code(&missing).await.unwrap_err();
    assert_eq!(error.tag(), Some(SystemErrorTag::NotFound));
    let text = format!("{error} {error:?}");
    assert!(text.contains("rsfx-no-such-program <redacted>"), "{text}");
    assert!(!text.contains("hunter2"), "{text}");

    let refused = [
        Command::make("a", ["b\0"]),
        Command::make("a", ["b"]).shell(Shell::System),
    ];
    for command in refused {
        let error = SPAWNER.exit_code(&command).await.unwrap_err();
        assert!(matches!(error.reason, Reason::BadArgument(_)), "{error}");
    }
}

#[tokio::test]
async fn closing_the_scope_kills_the_process_and_what_it_started() {
    let scope = Scope::new();
    let mut handle = SPAWNER.spawn(&long_running(), &scope).await.unwrap();
    wait_for_output(&mut handle).await;
    assert!(handle.is_running().await.unwrap());

    scope.close().await;
    assert!(!handle.is_running().await.unwrap());
    let (first, second) = tokio::join!(handle.exit_status(), handle.exit_status());
    let expected = match cfg!(windows) {
        true => ExitStatus::Exited(1),
        false => ExitStatus::Signaled(Signal::SIGTERM),
    };
    assert_eq!((first.unwrap(), second.unwrap()), (expected, expected));
    assert_eq!(handle.exit_code().await.is_ok(), cfg!(windows));
    wait_for_end_of_output(&mut handle).await;
}

#[tokio::test]
async fn detached_and_unrefed_processes_outlive_their_scope() {
    for (command, unref) in [
        (long_running().detached(true), false),
        (long_running(), true),
    ] {
        let scope = Scope::new();
        let mut handle = SPAWNER.spawn(&command, &scope).await.unwrap();
        wait_for_output(&mut handle).await;
        if unref {
            handle.unref();
        }
        scope.close().await;
        // A kill would have been waited for.
        assert!(handle.is_running().await.unwrap());

        handle.kill().await.unwrap();
        assert!(!handle.is_running().await.unwrap());
        wait_for_end_of_output(&mut handle).await;
    }
}

#[tokio::test]
async fn output_is_answered_at_the_exit_even_if_something_else_holds_the_pipe() {
    let command = script(
        "echo done; sleep 20 &",
        "echo done& start /b ping -n 8 127.0.0.1 >&2",
    );
    let started = Instant::now();
    assert_eq!(SPAWNER.lines(&command).await.unwrap(), ["done"]);
    assert!(started.elapsed() < Duration::from_secs(6));
}

#[cfg(unix)]
#[tokio::test]
async fn a_kill_escalates_to_sigkill() {
    let ignores_sigterm = script("trap '' TERM; echo ready; sleep 60; true", "");
    crate::scoped(|scope| async move {
        let mut handle = SPAWNER.spawn(&ignores_sigterm, &scope).await.unwrap();
        let mut ready = [0; 6];
        handle
            .stdout
            .as_mut()
            .unwrap()
            .read_exact(&mut ready)
            .await
            .unwrap();
        let options = KillOptions {
            force_kill_after: Some(Duration::from_millis(50)),
            ..KillOptions::default()
        };
        handle.kill_with(options).await.unwrap();
        assert_eq!(
            handle.exit_status().await.unwrap(),
            ExitStatus::Signaled(Signal::SIGKILL)
        );
        wait_for_end_of_output(&mut handle).await;
    })
    .await;
}

/// A process that is only a value, behind a spawner that starts nothing.
struct Fake(watch::Sender<Option<ExitStatus>>);

impl ChildProcess for Fake {
    fn pid(&self) -> ProcessId {
        7
    }

    fn exit_status(&self) -> BoxFuture<'_, Result<ExitStatus, PlatformError>> {
        Box::pin(async move {
            let mut exit = self.0.subscribe();
            Ok(exit.wait_for(Option::is_some).await.unwrap().unwrap())
        })
    }

    fn is_running(&self) -> BoxFuture<'_, Result<bool, PlatformError>> {
        Box::pin(async move { Ok(self.0.borrow().is_none()) })
    }

    fn kill<'a>(&'a self, options: &'a KillOptions) -> BoxFuture<'a, Result<(), PlatformError>> {
        self.0
            .send_replace(Some(ExitStatus::Signaled(options.kill_signal)));
        Box::pin(async { Ok(()) })
    }

    fn unref(&self) {}
}

struct FakeSpawner;

impl ChildProcessSpawner for FakeSpawner {
    fn spawn<'a>(
        &'a self,
        _: &'a Command,
        _: &'a Scope,
    ) -> BoxFuture<'a, Result<ChildProcessHandle, PlatformError>> {
        Box::pin(async {
            let exited = watch::Sender::new(Some(ExitStatus::Exited(4)));
            let mut handle = ChildProcessHandle::make(Fake(exited));
            handle.stdout = Some(Box::pin(&b"a\nb"[..]));
            Ok(handle)
        })
    }
}

#[tokio::test]
async fn a_process_of_another_spawner_gets_the_same_handle_and_helpers() {
    let spawner: Arc<dyn ChildProcessSpawner> = Arc::new(FakeSpawner);
    let command = Command::make("anything", [""; 0]);
    assert_eq!(spawner.exit_code(&command).await.unwrap(), 4);
    assert_eq!(spawner.lines(&command).await.unwrap(), ["a", "b"]);

    let handle = ChildProcessHandle::make(Fake(watch::Sender::new(None)));
    // On a spawned task, as a service would wait for it.
    let exit = tokio::spawn(handle.exit_status());
    assert!(handle.is_running().await.unwrap());
    handle.kill().await.unwrap();
    assert_eq!(
        exit.await.unwrap().unwrap(),
        ExitStatus::Signaled(Signal::SIGTERM)
    );
    let error = handle.exit_code().await.unwrap_err();
    assert!(error.to_string().contains("signal: 'SIGTERM'"), "{error}");
}

#[test]
fn options_reach_the_commands_of_a_pipeline_they_are_about() {
    let command = Command::make("a", ["1"])
        .pipe_to(Command::make("b", ["2"]))
        .cwd("dir")
        .stdin(CommandInput::Ignore)
        .stdout(CommandOutput::Inherit)
        .prefix("time", ["-p"]);
    let Command::Piped(PipedCommand { left, right, .. }) = command else {
        panic!("a pipeline");
    };
    let (Command::Standard(left), Command::Standard(right)) = (*left, *right) else {
        panic!("of two");
    };
    assert_eq!(left.command, "time");
    assert_eq!(left.args, ["-p", "a", "1"].map(Word::from));
    assert_eq!(right.args, ["2"].map(Word::from));
    assert_eq!(left.options.cwd, right.options.cwd);
    assert!(matches!(left.options.stdin, CommandInput::Ignore));
    assert!(matches!(left.options.stdout, CommandOutput::Pipe));
    assert!(matches!(right.options.stdin, CommandInput::Pipe));
    assert!(matches!(right.options.stdout, CommandOutput::Inherit));
}
