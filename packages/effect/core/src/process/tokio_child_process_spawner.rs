use std::future::Future;
use std::io::{self, PipeReader, PipeWriter};
use std::pin::pin;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::task::{Context, Poll};
use std::time::Duration;

use futures_core::future::BoxFuture;
use tokio::process::{Child, Command as TokioCommand};
use tokio::sync::watch;

use super::command_line::{self, Format};
use super::{
    ChildProcess, ChildProcessHandle, ChildProcessSpawner, Command, CommandInput, CommandOutput,
    ExitStatus, KillOptions, PipeFrom, ProcessId, Shell, Signal, StandardCommand, Word,
};
use crate::{PlatformError, Scope, SystemErrorTag};

const MODULE: &str = "ChildProcess";
/// How long a kill waits for the rest of the process group once its leader has exited.
const GROUP_GRACE: Duration = Duration::from_secs(1);
const GROUP_POLL_INTERVAL: Duration = Duration::from_millis(10);

/// Runs commands on this machine, as Effect's `NodeChildProcessSpawner`. Spawn inside a tokio
/// runtime that outlives the process: it is what sees the exit.
///
/// A kill ends the whole process group on Unix and the process tree on Windows, where what
/// outlives the process itself is left running.
#[derive(Clone, Copy, Debug, Default)]
pub struct TokioChildProcessSpawner;

impl ChildProcessSpawner for TokioChildProcessSpawner {
    fn spawn<'a>(
        &'a self,
        command: &'a Command,
        scope: &'a Scope,
    ) -> BoxFuture<'a, Result<ChildProcessHandle, PlatformError>> {
        Box::pin(async move {
            match command {
                Command::Standard(command) => {
                    let (child, process) = spawn_stage(command, Stage::default(), scope).await?;
                    Ok(handle(child, process))
                }
                Command::Piped(_) => spawn_pipeline(command, scope).await,
            }
        })
    }
}

/// The three pipes of a spawned child, those it has.
type Pipes = (
    Option<tokio::process::ChildStdin>,
    Option<tokio::process::ChildStdout>,
    Option<tokio::process::ChildStderr>,
);

fn handle((stdin, stdout, stderr): Pipes, process: impl ChildProcess) -> ChildProcessHandle {
    let mut handle = ChildProcessHandle::make(process);
    handle.stdin = stdin.map(|stdin| Box::pin(stdin) as _);
    handle.stdout = stdout.map(|stdout| Box::pin(stdout) as _);
    handle.stderr = stderr.map(|stderr| Box::pin(stderr) as _);
    handle
}

/// What a pipeline gives one of its commands in place of the pipes of its own.
#[derive(Default)]
struct Stage {
    input: Option<PipeReader>,
    output: Option<(PipeFrom, PipeWriter)>,
}

async fn spawn_pipeline(
    command: &Command,
    scope: &Scope,
) -> Result<ChildProcessHandle, PlatformError> {
    fn flatten<'a>(
        command: &'a Command,
        commands: &mut Vec<&'a StandardCommand>,
        pipes: &mut Vec<PipeFrom>,
    ) {
        match command {
            Command::Standard(command) => commands.push(command),
            Command::Piped(command) => {
                flatten(&command.left, commands, pipes);
                pipes.push(command.options.from);
                flatten(&command.right, commands, pipes);
            }
        }
    }
    let (mut commands, mut froms) = (Vec::new(), Vec::new());
    flatten(command, &mut commands, &mut froms);

    let mut froms = froms.into_iter();
    let mut input = None;
    let mut pipes: Pipes = (None, None, None);
    let mut processes = Vec::with_capacity(commands.len());
    for (index, command) in commands.into_iter().enumerate() {
        let mut stage = Stage {
            input: input.take(),
            output: None,
        };
        if let Some(from) = froms.next() {
            let (reader, writer) =
                io::pipe().map_err(|error| failed("spawn", &label(command), error))?;
            stage.output = Some((from, writer));
            input = Some(reader);
        }
        let ((stdin, stdout, stderr), process) = spawn_stage(command, stage, scope).await?;
        if index == 0 {
            pipes.0 = stdin;
        }
        (pipes.1, pipes.2) = (stdout, stderr);
        processes.push(process);
    }
    Ok(handle(pipes, Pipeline(processes)))
}

async fn spawn_stage(
    command: &StandardCommand,
    stage: Stage,
    scope: &Scope,
) -> Result<(Pipes, TokioProcess), PlatformError> {
    let options = &command.options;
    let bad_argument =
        |description: String| PlatformError::bad_argument(MODULE, "spawn", description);
    if options.shell.is_some() && !command.args.is_empty() {
        return Err(bad_argument(
            "The shell option cannot be combined with arguments; pass the whole script as the command"
                .into(),
        ));
    }
    if let Some(description) = find_nul(command) {
        return Err(bad_argument(description));
    }
    if let Some(cwd) = &options.cwd {
        // Unix reports a missing directory as if the program were.
        tokio::fs::metadata(cwd).await.map_err(|error| {
            PlatformError::from_io("FileSystem", "access", error).with_path(cwd)
        })?;
    }

    let label = label(command);
    let mut child = build(command, stage)
        .and_then(|mut command| command.spawn())
        .map_err(|error| failed("spawn", &label, error))?;
    let pipes = (child.stdin.take(), child.stdout.take(), child.stderr.take());
    let process = TokioProcess(Arc::new(Process {
        pid: child.id().expect("a process that was not waited for"),
        #[cfg(unix)]
        owns_group: options.detached != Some(false),
        kill: options.kill_options(),
        label,
        referenced: AtomicBool::new(options.detached != Some(true)),
        state: Mutex::new(State {
            child,
            exited: false,
            #[cfg(unix)]
            group_empty: false,
        }),
        exit: watch::Sender::new(None),
    }));

    let watched = Arc::clone(&process.0);
    crate::tracer::spawn(&tokio::runtime::Handle::current(), async move {
        let exit = std::future::poll_fn(|cx| watched.poll_exit(cx)).await;
        watched.exit.send_replace(Some(exit));
    });
    let released = Arc::clone(&process.0);
    scope.add_finalizer(async move { released.release().await });
    Ok((pipes, process))
}

fn build(command: &StandardCommand, stage: Stage) -> io::Result<TokioCommand> {
    let options = &command.options;
    let mut built = program(command);
    if let Some(cwd) = &options.cwd {
        built.current_dir(cwd);
    }
    if let Some(env) = &options.env {
        if !options.extend_env {
            built.env_clear();
            #[cfg(windows)]
            built.envs(
                REQUIRED_ENV
                    .iter()
                    .filter_map(|name| std::env::var_os(name).map(|value| (name, value))),
            );
        }
        for (name, value) in env {
            match value {
                Some(value) => built.env(name, value.value()),
                None => built.env_remove(name),
            };
        }
    }

    built.stdin(match (stage.input, &options.stdin) {
        (Some(reader), _) => reader.into(),
        (None, CommandInput::Pipe) => Stdio::piped(),
        (None, CommandInput::Inherit) => Stdio::inherit(),
        (None, CommandInput::Ignore) => Stdio::null(),
        (None, CommandInput::File(file)) => file.try_clone()?.into(),
    });
    let output = |output: &CommandOutput, own: PipeFrom| {
        Ok::<Stdio, io::Error>(match (output, &stage.output) {
            (CommandOutput::Pipe, None) => Stdio::piped(),
            (CommandOutput::Pipe, Some((from, writer))) => {
                match *from == own || *from == PipeFrom::All {
                    true => writer.try_clone()?.into(),
                    // Nobody can read it, so a full pipe would block the command.
                    false => Stdio::null(),
                }
            }
            (CommandOutput::Inherit, _) => Stdio::inherit(),
            (CommandOutput::Ignore, _) => Stdio::null(),
            (CommandOutput::File(file), _) => file.try_clone()?.into(),
        })
    };
    built.stdout(output(&options.stdout, PipeFrom::Stdout)?);
    built.stderr(output(&options.stderr, PipeFrom::Stderr)?);

    #[cfg(unix)]
    if options.detached != Some(false) {
        // SAFETY: `setsid` and reading `errno` are async-signal-safe.
        unsafe {
            built.pre_exec(|| match libc::setsid() {
                -1 => Err(io::Error::last_os_error()),
                _ => Ok(()),
            });
        }
    }
    #[cfg(windows)]
    built.creation_flags(creation_flags(options));
    Ok(built)
}

/// The flags libuv picks for Node's `detached` and `windowsHide`.
#[cfg(windows)]
fn creation_flags(options: &super::CommandOptions) -> u32 {
    let detached = options.detached == Some(true);
    // A console of its own, though hidden, would take the place of the one it inherits.
    let inherits = matches!(options.stdin, CommandInput::Inherit)
        || matches!(options.stdout, CommandOutput::Inherit)
        || matches!(options.stderr, CommandOutput::Inherit);
    let mut flags = 0;
    if detached {
        flags |= DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP;
    }
    if options.windows_hide.unwrap_or(!detached) && !inherits {
        flags |= CREATE_NO_WINDOW;
    }
    flags
}

#[cfg(windows)]
const DETACHED_PROCESS: u32 = 0x0000_0008;
#[cfg(windows)]
const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// What libuv, and so Node, always passes on, because Windows programs fail without it.
#[cfg(windows)]
const REQUIRED_ENV: [&str; 11] = [
    "HOMEDRIVE",
    "HOMEPATH",
    "LOGONSERVER",
    "PATH",
    "SYSTEMDRIVE",
    "SYSTEMROOT",
    "TEMP",
    "USERDOMAIN",
    "USERNAME",
    "USERPROFILE",
    "WINDIR",
];

/// The program with its arguments, or the shell with its script, as Node runs either.
fn program(command: &StandardCommand) -> TokioCommand {
    let Some(shell) = &command.options.shell else {
        let mut built = TokioCommand::new(&command.command);
        built.args(command.args.iter().map(Word::value));
        return built;
    };
    let shell = match shell {
        Shell::Program(program) => program.clone(),
        #[cfg(unix)]
        Shell::System => "/bin/sh".into(),
        #[cfg(windows)]
        Shell::System => std::env::var_os("COMSPEC").unwrap_or_else(|| "cmd.exe".into()),
    };
    let mut built = TokioCommand::new(&shell);
    #[cfg(windows)]
    if std::path::Path::new(&shell)
        .file_stem()
        .is_some_and(|name| name.eq_ignore_ascii_case("cmd"))
    {
        // `cmd` strips the outer quotes and reads the rest as written, so nothing may escape it.
        let mut script = std::ffi::OsString::from("\"");
        script.push(&command.command);
        script.push("\"");
        built.args(["/d", "/s", "/c"]).raw_arg(script);
        return built;
    }
    built.arg("-c").arg(&command.command);
    built
}

/// std refuses NUL too, but as an error of the platform.
fn find_nul(command: &StandardCommand) -> Option<String> {
    let has_nul = |text: &std::ffi::OsStr| text.as_encoded_bytes().contains(&0);
    if has_nul(&command.command) {
        return Some("The command contains a NUL character".into());
    }
    if let Some(index) = command.args.iter().position(|arg| has_nul(arg.value())) {
        return Some(format!("Argument {} contains a NUL character", index + 1));
    }
    let mut env = command.options.env.iter().flatten();
    env.find(|(_, value)| value.as_ref().is_some_and(|value| has_nul(value.value())))
        .map(|(name, _)| {
            let name = name.display();
            format!("The environment variable {name} contains a NUL character")
        })
}

/// How errors name the command, secrets hidden.
fn label(command: &StandardCommand) -> String {
    let format = match cfg!(windows) {
        true => Format::Windows,
        false => Format::Posix,
    };
    let program = Word::Plain(command.command.clone());
    command_line::display([&program].into_iter().chain(&command.args), format)
}

fn failed(method: &'static str, label: &str, error: io::Error) -> PlatformError {
    PlatformError::from_io(MODULE, method, error).with_path(label)
}

#[derive(Clone)]
struct TokioProcess(Arc<Process>);

struct Process {
    pid: ProcessId,
    /// It leads a process group, whose id is its pid.
    #[cfg(unix)]
    owns_group: bool,
    kill: KillOptions,
    label: String,
    /// Cleared, the scope no longer kills it.
    referenced: AtomicBool,
    state: Mutex<State>,
    exit: watch::Sender<Option<Result<ExitStatus, PlatformError>>>,
}

/// The lock is held while the child is reaped, so nothing signals a pid that is free again.
struct State {
    child: Child,
    exited: bool,
    /// Once empty, a group's id can be given to another, so it is never signalled again.
    #[cfg(unix)]
    group_empty: bool,
}

impl Process {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn poll_exit(&self, cx: &mut Context<'_>) -> Poll<Result<ExitStatus, PlatformError>> {
        let mut state = self.state();
        let status = std::task::ready!(pin!(state.child.wait()).poll(cx));
        state.exited = true;
        let status = status
            .map(exit_status)
            .map_err(|error| failed("exitCode", &self.label, error));
        #[cfg(unix)]
        if self.owns_group {
            // Now, while the group's id is unlikely to be reused. What a failed process leaves
            // behind ends with it.
            let failed = matches!(status, Ok(ExitStatus::Exited(code)) if code != 0);
            let signal = match failed && self.referenced.load(Ordering::Acquire) {
                true => self.kill.kill_signal.number(),
                false => 0,
            };
            let _ = self.signal_group(&mut state, signal);
        }
        Poll::Ready(status)
    }

    async fn exit(&self) -> Result<ExitStatus, PlatformError> {
        let mut exit = self.exit.subscribe();
        let exit = exit.wait_for(Option::is_some).await;
        exit.expect("`self` holds the sender")
            .clone()
            .expect("waited for a value")
    }

    /// The process or anything else in its group.
    fn is_alive(&self) -> bool {
        #[cfg_attr(windows, allow(unused_mut))]
        let mut state = self.state();
        if !state.exited {
            return true;
        }
        #[cfg(unix)]
        if self.owns_group {
            return match self.signal_group(&mut state, 0) {
                Ok(alive) => alive,
                Err(error) => error.raw_os_error() == Some(libc::EPERM),
            };
        }
        false
    }

    /// `false` for a group with nobody left in it.
    #[cfg(unix)]
    fn signal_group(&self, state: &mut State, signal: i32) -> io::Result<bool> {
        if state.group_empty {
            return Ok(false);
        }
        match send(-self.pid.cast_signed(), signal) {
            Ok(()) => Ok(true),
            Err(error) if error.raw_os_error() == Some(libc::ESRCH) => {
                state.group_empty = true;
                Ok(false)
            }
            Err(error) => Err(error),
        }
    }

    /// Signals the group, or the process alone when it leads none.
    #[cfg(unix)]
    async fn signal(&self, signal: Signal) -> Result<(), PlatformError> {
        let mut state = self.state();
        let signal = signal.number();
        if self.owns_group {
            let signalled = match self.signal_group(&mut state, signal) {
                Ok(signalled) => signalled,
                // Only zombies are left in the group (macOS).
                Err(error) => state.exited && error.raw_os_error() == Some(libc::EPERM),
            };
            if signalled {
                return Ok(());
            }
        }
        if state.exited {
            return Err(self.kill_failed());
        }
        send(self.pid.cast_signed(), signal).map_err(|error| failed("kill", &self.label, error))
    }

    /// Ends the process tree. Windows has no signals to send it.
    #[cfg(windows)]
    async fn signal(&self, _signal: Signal) -> Result<(), PlatformError> {
        if self.state().exited {
            return Ok(());
        }
        let taskkill = TokioCommand::new("taskkill")
            .args(["/pid", &self.pid.to_string(), "/T", "/F"])
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await;
        if taskkill.is_ok_and(|status| status.success()) {
            return Ok(());
        }
        // It may have exited meanwhile, or only a process it started could not be ended.
        let mut state = self.state();
        match state.exited {
            true => Ok(()),
            false => state.child.start_kill().map_err(|_| self.kill_failed()),
        }
    }

    fn kill_failed(&self) -> PlatformError {
        PlatformError::system_error(
            SystemErrorTag::Unknown,
            MODULE,
            "kill",
            "Failed to kill child process",
        )
        .with_path(&self.label)
    }

    /// Waits until nothing is alive, for at most `limit`. On tokio's clock, not `rsfx::clock`: a
    /// test's clock does not move the operating system.
    async fn wait_gone(&self, limit: Duration) {
        let gone = async {
            let _ = self.exit().await;
            while self.is_alive() {
                tokio::time::sleep(GROUP_POLL_INTERVAL).await;
            }
        };
        let _ = tokio::time::timeout(limit, gone).await;
    }

    async fn terminate(&self, options: &KillOptions) -> Result<(), PlatformError> {
        self.signal(options.kill_signal).await?;
        match options.force_kill_after {
            None => {
                self.exit().await?;
                self.wait_gone(GROUP_GRACE).await;
            }
            Some(limit) => {
                self.wait_gone(limit).await;
                if self.is_alive() {
                    self.signal(Signal::SIGKILL).await?;
                    self.wait_gone(GROUP_GRACE).await;
                }
            }
        }
        self.exit().await.map(drop)
    }

    /// The scope closed.
    async fn release(&self) {
        let referenced = self.referenced.load(Ordering::Acquire);
        if referenced && self.is_alive() {
            let _ = self.terminate(&self.kill).await;
        }
    }
}

#[cfg(unix)]
fn send(target: i32, signal: i32) -> io::Result<()> {
    // SAFETY: `kill` reads no memory of ours.
    match unsafe { libc::kill(target, signal) } {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

fn exit_status(status: std::process::ExitStatus) -> ExitStatus {
    #[cfg(unix)]
    if let Some(signal) = std::os::unix::process::ExitStatusExt::signal(&status) {
        return ExitStatus::Signaled(Signal::from_number(signal));
    }
    ExitStatus::Exited(status.code().expect("no signal ended it"))
}

impl ChildProcess for TokioProcess {
    fn pid(&self) -> ProcessId {
        self.0.pid
    }

    fn exit_status(&self) -> BoxFuture<'_, Result<ExitStatus, PlatformError>> {
        Box::pin(self.0.exit())
    }

    fn is_running(&self) -> BoxFuture<'_, Result<bool, PlatformError>> {
        let exit = self.0.exit.borrow().clone();
        Box::pin(async move { exit.transpose().map(|exit| exit.is_none()) })
    }

    fn kill<'a>(&'a self, options: &'a KillOptions) -> BoxFuture<'a, Result<(), PlatformError>> {
        Box::pin(self.0.terminate(options))
    }

    fn unref(&self) {
        self.0.referenced.store(false, Ordering::Release);
    }
}

/// Reports the exit of its last command, and kills and unrefs them all.
struct Pipeline(Vec<TokioProcess>);

impl Pipeline {
    fn last(&self) -> &TokioProcess {
        self.0.last().expect("a pipeline has two commands or more")
    }
}

impl ChildProcess for Pipeline {
    fn pid(&self) -> ProcessId {
        self.last().pid()
    }

    fn exit_status(&self) -> BoxFuture<'_, Result<ExitStatus, PlatformError>> {
        self.last().exit_status()
    }

    fn is_running(&self) -> BoxFuture<'_, Result<bool, PlatformError>> {
        self.last().is_running()
    }

    fn kill<'a>(&'a self, options: &'a KillOptions) -> BoxFuture<'a, Result<(), PlatformError>> {
        Box::pin(async move {
            for process in self.0.iter().rev() {
                // One that has already exited cannot be killed.
                let _ = process.kill(options).await;
            }
            Ok(())
        })
    }

    fn unref(&self) {
        for process in &self.0 {
            process.unref();
        }
    }
}
