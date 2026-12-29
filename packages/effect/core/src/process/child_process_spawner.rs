use std::fmt;
use std::future::Future;
use std::pin::{Pin, pin};
use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite};

use super::{Command, KillOptions, Signal};
use crate::{PlatformError, Scope, SystemErrorTag, scoped};

/// A Windows code above `i32::MAX`, as a crash has, is negative: an access violation is
/// `-1073741819`, where Node gives `3221225477`. `cast_unsigned` gives Node's.
pub type ExitCode = i32;
pub type ProcessId = u32;

/// How a process ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExitStatus {
    Exited(ExitCode),
    Signaled(Signal),
}

/// Starts processes, as Effect's `ChildProcessSpawner`. A service that runs programs takes an
/// `Arc<dyn ChildProcessSpawner>`: [`TokioChildProcessSpawner`](super::TokioChildProcessSpawner),
/// or a fake in a test.
///
/// The provided methods own the process: they drain what they do not return, and return once it
/// has exited, even if a process it started still holds its pipes. They leave a piped stdin open,
/// as Effect's do, so give a command that reads it [`CommandInput::Ignore`](super::CommandInput).
pub trait ChildProcessSpawner: Send + Sync + 'static {
    /// Starts `command` until `scope` closes, which kills it, unless it is `detached(true)` or
    /// was [`unref`](ChildProcessHandle::unref)ed.
    fn spawn<'a>(
        &'a self,
        command: &'a Command,
        scope: &'a Scope,
    ) -> BoxFuture<'a, Result<ChildProcessHandle, PlatformError>>;

    /// Fails when a signal ended the process.
    fn exit_code<'a>(
        &'a self,
        command: &'a Command,
    ) -> BoxFuture<'a, Result<ExitCode, PlatformError>> {
        Box::pin(scoped(move |scope| async move {
            let mut handle = self.spawn(command, &scope).await?;
            let exit_code = handle.exit_code();
            let discard = read_outputs(handle.stdout.take(), handle.stderr.take(), |_, _| {});
            let discard = async {
                match discard.await {
                    Ok(()) => std::future::pending().await,
                    Err(error) => error,
                }
            };
            tokio::select! {
                exit_code = exit_code => exit_code,
                error = discard => Err(error),
            }
        }))
    }

    /// The lines of stdout, however the process exits.
    fn lines<'a>(
        &'a self,
        command: &'a Command,
    ) -> BoxFuture<'a, Result<Vec<String>, PlatformError>> {
        self.lines_with(command, OutputOptions::default())
    }

    fn lines_with<'a>(
        &'a self,
        command: &'a Command,
        options: OutputOptions,
    ) -> BoxFuture<'a, Result<Vec<String>, PlatformError>> {
        let output = self.string_with(command, options);
        Box::pin(async move { Ok(split_lines(&output.await?)) })
    }

    /// All of stdout as UTF-8, however the process exits.
    fn string<'a>(&'a self, command: &'a Command) -> BoxFuture<'a, Result<String, PlatformError>> {
        self.string_with(command, OutputOptions::default())
    }

    fn string_with<'a>(
        &'a self,
        command: &'a Command,
        options: OutputOptions,
    ) -> BoxFuture<'a, Result<String, PlatformError>> {
        Box::pin(scoped(move |scope| async move {
            let mut handle = self.spawn(command, &scope).await?;
            let exit_status = handle.exit_status();
            let mut output = Vec::new();
            {
                let mut reading = pin!(read_outputs(
                    handle.stdout.take(),
                    handle.stderr.take(),
                    |source, chunk| {
                        if source == Source::Stdout || options.include_stderr {
                            output.extend_from_slice(chunk);
                        }
                    },
                ));
                let mut exit_status = pin!(exit_status);
                tokio::select! {
                    read = &mut reading => {
                        read?;
                        exit_status.await?;
                    }
                    status = &mut exit_status => {
                        status?;
                        drop(handle);
                        // Most often this ends whoever still holds the pipes. What the process
                        // itself wrote fits in them, so one that got away is not waited for.
                        scope.close().await;
                        if let Ok(read) = tokio::time::timeout(PIPE_GRACE, reading).await {
                            read?;
                        }
                    }
                }
            }
            let text = String::from_utf8_lossy(&output);
            // `TextDecoder` drops it too.
            Ok(text.strip_prefix('\u{feff}').unwrap_or(&text).to_owned())
        }))
    }
}

const PIPE_GRACE: Duration = Duration::from_secs(1);

#[derive(Clone, Copy, Debug, Default)]
pub struct OutputOptions {
    /// Adds stderr, interleaved with stdout.
    pub include_stderr: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Source {
    Stdout,
    Stderr,
}

type Output = Option<Pin<Box<dyn AsyncRead + Send>>>;

async fn read_outputs(
    mut stdout: Output,
    mut stderr: Output,
    mut on_chunk: impl FnMut(Source, &[u8]) + Send,
) -> Result<(), PlatformError> {
    async fn read(output: &mut Output, buffer: &mut [u8]) -> std::io::Result<usize> {
        match output {
            Some(output) => output.read(buffer).await,
            None => Ok(0),
        }
    }

    let (mut out, mut err) = (vec![0; 8192], vec![0; 8192]);
    while stdout.is_some() || stderr.is_some() {
        let (source, read, buffer, output) = tokio::select! {
            read = read(&mut stdout, &mut out), if stdout.is_some() => {
                (Source::Stdout, read, &out, &mut stdout)
            }
            read = read(&mut stderr, &mut err), if stderr.is_some() => {
                (Source::Stderr, read, &err, &mut stderr)
            }
        };
        let method = match source {
            Source::Stdout => "fromReadable(stdout)",
            Source::Stderr => "fromReadable(stderr)",
        };
        match read.map_err(|error| PlatformError::from_io("ChildProcess", method, error))? {
            0 => *output = None,
            length => on_chunk(source, &buffer[..length]),
        }
    }
    Ok(())
}

/// Splits at `\n`, `\r\n` and a lone `\r`, as `Stream.splitLines`.
pub(super) fn split_lines(mut text: &str) -> Vec<String> {
    let mut lines = Vec::new();
    while let Some(end) = text.find(['\r', '\n']) {
        lines.push(text[..end].to_owned());
        let rest = &text[end..];
        text = rest.strip_prefix("\r\n").unwrap_or(&rest[1..]);
    }
    if !text.is_empty() {
        lines.push(text.to_owned());
    }
    lines
}

/// A running process behind a [`ChildProcessHandle`]. Implement it to run processes some other
/// way, such as over a raw Windows process handle, and give it to [`ChildProcessHandle::make`].
pub trait ChildProcess: Send + Sync + 'static {
    fn pid(&self) -> ProcessId;

    /// Waits for the exit. Called any number of times, at once and after the exit too.
    fn exit_status(&self) -> BoxFuture<'_, Result<ExitStatus, PlatformError>>;

    fn is_running(&self) -> BoxFuture<'_, Result<bool, PlatformError>>;

    /// Ends the process and waits until it has exited.
    fn kill<'a>(&'a self, options: &'a KillOptions) -> BoxFuture<'a, Result<(), PlatformError>>;

    /// Leaves the process running when its scope closes.
    fn unref(&self);
}

/// A started process, as Effect's. Dropping it never kills the process; its scope does.
///
/// The futures its methods return do not borrow it, so one can wait for the exit while another
/// reads `stdout`.
pub struct ChildProcessHandle {
    /// What [`CommandInput::Pipe`](super::CommandInput::Pipe) writes to. Drop it to end the input:
    /// `shutdown` alone does not.
    pub stdin: Option<Pin<Box<dyn AsyncWrite + Send>>>,
    /// Read it, or the process blocks once the pipe is full.
    pub stdout: Option<Pin<Box<dyn AsyncRead + Send>>>,
    pub stderr: Option<Pin<Box<dyn AsyncRead + Send>>>,
    process: Arc<dyn ChildProcess>,
}

impl fmt::Debug for ChildProcessHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChildProcessHandle")
            .field("pid", &self.pid())
            .finish_non_exhaustive()
    }
}

// The methods return `impl Future` because a handle is not `Sync`: an `async fn(&self)` could
// not run on a spawned task.
impl ChildProcessHandle {
    /// A handle over `process`, for a spawner of your own. Set the pipes it has.
    pub fn make(process: impl ChildProcess) -> Self {
        Self {
            stdin: None,
            stdout: None,
            stderr: None,
            process: Arc::new(process),
        }
    }

    pub fn pid(&self) -> ProcessId {
        self.process.pid()
    }

    /// Waits for the process to end.
    pub fn exit_status(
        &self,
    ) -> impl Future<Output = Result<ExitStatus, PlatformError>> + Send + use<> {
        let process = Arc::clone(&self.process);
        async move { process.exit_status().await }
    }

    /// Waits for the process to end, and fails when a signal ended it.
    pub fn exit_code(
        &self,
    ) -> impl Future<Output = Result<ExitCode, PlatformError>> + Send + use<> {
        let exit_status = self.exit_status();
        async move {
            match exit_status.await? {
                ExitStatus::Exited(code) => Ok(code),
                ExitStatus::Signaled(signal) => Err(PlatformError::system_error(
                    SystemErrorTag::Unknown,
                    "ChildProcess",
                    "exitCode",
                    format!("Process interrupted due to receipt of signal: '{signal}'"),
                )),
            }
        }
    }

    pub fn is_running(&self) -> impl Future<Output = Result<bool, PlatformError>> + Send + use<> {
        let process = Arc::clone(&self.process);
        async move { process.is_running().await }
    }

    /// Sends SIGTERM and waits for the exit, however long it takes.
    pub fn kill(&self) -> impl Future<Output = Result<(), PlatformError>> + Send + use<> {
        self.kill_with(KillOptions::default())
    }

    /// Ends the process and waits for the exit. What it started ends too, except on Windows once
    /// the process itself has exited, and on Unix with `detached(false)`. On Unix, killing one that
    /// has already gone fails.
    pub fn kill_with(
        &self,
        options: KillOptions,
    ) -> impl Future<Output = Result<(), PlatformError>> + Send + use<> {
        let process = Arc::clone(&self.process);
        async move { process.kill(&options).await }
    }

    /// Leaves the process running when its scope closes.
    pub fn unref(&self) {
        self.process.unref();
    }
}
