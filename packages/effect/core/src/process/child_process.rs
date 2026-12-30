use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fmt;
use std::fs::File;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use super::Word;

/// A process, or a pipeline of them, not yet started, as Effect's `Command`.
///
/// Set on a pipeline, `stdin` reaches its first command and `stdout` and `stderr` its last, whose
/// ends the handle holds. Every other option reaches all of its commands.
#[derive(Clone, Debug)]
#[allow(
    clippy::large_enum_variant,
    reason = "a program holds a few at most, and a box would be in the way of every match"
)]
pub enum Command {
    Standard(StandardCommand),
    Piped(PipedCommand),
}

/// One program. A [`ChildProcessSpawner`](super::ChildProcessSpawner) reads it.
#[derive(Clone, Debug)]
pub struct StandardCommand {
    pub command: OsString,
    pub args: Vec<Word>,
    pub options: CommandOptions,
}

#[derive(Clone, Debug)]
pub struct PipedCommand {
    pub left: Box<Command>,
    pub right: Box<Command>,
    pub options: PipeOptions,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct PipeOptions {
    pub from: PipeFrom,
}

/// Which output of the left command the right one reads. The other is discarded.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PipeFrom {
    #[default]
    Stdout,
    Stderr,
    /// Both, interleaved.
    All,
}

/// `Default` means what Effect's default does.
#[derive(Clone, Debug, Default)]
pub struct CommandOptions {
    pub cwd: Option<PathBuf>,
    /// `None` inherits ours. Otherwise the child gets only these, unless `extend_env`. A `None`
    /// value removes an inherited variable.
    pub env: Option<BTreeMap<OsString, Option<Word>>>,
    pub extend_env: bool,
    /// Runs `command` as this shell's script. Such a command has no `args`.
    pub shell: Option<Shell>,
    /// `None` leads its own process group on Unix, so that all of it is killed, and none on
    /// Windows. Only `Some(true)` also outlives its scope.
    pub detached: Option<bool>,
    /// Whether Windows opens no console window for it. `None` hides it unless `detached`.
    pub windows_hide: Option<bool>,
    pub stdin: CommandInput,
    pub stdout: CommandOutput,
    pub stderr: CommandOutput,
    /// How the closing scope kills it, with `force_kill_after`.
    pub kill_signal: Signal,
    pub force_kill_after: Option<Duration>,
}

/// A shell that runs a whole script.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Shell {
    /// `/bin/sh`, or `cmd.exe` on Windows, which no
    /// [`Format`](super::command_line::Format) quotes for.
    System,
    Program(OsString),
}

#[derive(Clone, Debug, Default)]
pub enum CommandInput {
    #[default]
    Pipe,
    Inherit,
    Ignore,
    File(Arc<File>),
}

#[derive(Clone, Debug, Default)]
pub enum CommandOutput {
    #[default]
    Pipe,
    Inherit,
    Ignore,
    File(Arc<File>),
}

/// How to end a process. `Default` sends SIGTERM and waits for as long as it takes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KillOptions {
    pub kill_signal: Signal,
    /// How long to wait before SIGKILL; `None` never sends it.
    pub force_kill_after: Option<Duration>,
}

/// A Unix signal. Windows has none: every signal there ends the process at once.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Signal {
    SIGABRT,
    SIGALRM,
    SIGBUS,
    SIGCHLD,
    SIGCONT,
    SIGFPE,
    SIGHUP,
    SIGILL,
    SIGINT,
    SIGIO,
    SIGKILL,
    SIGPIPE,
    SIGPROF,
    SIGQUIT,
    SIGSEGV,
    SIGSTOP,
    SIGSYS,
    #[default]
    SIGTERM,
    SIGTRAP,
    SIGTSTP,
    SIGTTIN,
    SIGTTOU,
    SIGURG,
    SIGUSR1,
    SIGUSR2,
    SIGVTALRM,
    SIGWINCH,
    SIGXCPU,
    SIGXFSZ,
    /// One that not every Unix has, by its number.
    Other(i32),
}

impl fmt::Display for Signal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Other(number) => write!(f, "signal {number}"),
            named => fmt::Debug::fmt(named, f),
        }
    }
}

#[cfg(unix)]
impl Signal {
    const NUMBERS: [(Self, i32); 29] = [
        (Self::SIGABRT, libc::SIGABRT),
        (Self::SIGALRM, libc::SIGALRM),
        (Self::SIGBUS, libc::SIGBUS),
        (Self::SIGCHLD, libc::SIGCHLD),
        (Self::SIGCONT, libc::SIGCONT),
        (Self::SIGFPE, libc::SIGFPE),
        (Self::SIGHUP, libc::SIGHUP),
        (Self::SIGILL, libc::SIGILL),
        (Self::SIGINT, libc::SIGINT),
        (Self::SIGIO, libc::SIGIO),
        (Self::SIGKILL, libc::SIGKILL),
        (Self::SIGPIPE, libc::SIGPIPE),
        (Self::SIGPROF, libc::SIGPROF),
        (Self::SIGQUIT, libc::SIGQUIT),
        (Self::SIGSEGV, libc::SIGSEGV),
        (Self::SIGSTOP, libc::SIGSTOP),
        (Self::SIGSYS, libc::SIGSYS),
        (Self::SIGTERM, libc::SIGTERM),
        (Self::SIGTRAP, libc::SIGTRAP),
        (Self::SIGTSTP, libc::SIGTSTP),
        (Self::SIGTTIN, libc::SIGTTIN),
        (Self::SIGTTOU, libc::SIGTTOU),
        (Self::SIGURG, libc::SIGURG),
        (Self::SIGUSR1, libc::SIGUSR1),
        (Self::SIGUSR2, libc::SIGUSR2),
        (Self::SIGVTALRM, libc::SIGVTALRM),
        (Self::SIGWINCH, libc::SIGWINCH),
        (Self::SIGXCPU, libc::SIGXCPU),
        (Self::SIGXFSZ, libc::SIGXFSZ),
    ];

    pub(super) fn number(self) -> i32 {
        match self {
            Self::Other(number) => number,
            named => {
                let found = Self::NUMBERS.iter().find(|(signal, _)| *signal == named);
                found.expect("every named signal has a number").1
            }
        }
    }

    pub(super) fn from_number(number: i32) -> Self {
        Self::NUMBERS
            .iter()
            .find(|(_, known)| *known == number)
            .map_or(Self::Other(number), |(signal, _)| *signal)
    }
}

impl CommandOptions {
    /// The part of the options that says how to end the process.
    pub fn kill_options(&self) -> KillOptions {
        KillOptions {
            kill_signal: self.kill_signal,
            force_kill_after: self.force_kill_after,
        }
    }
}

impl Command {
    /// The program `command` with `args`; `[""; 0]` for none. No shell reads them.
    pub fn make(
        command: impl Into<OsString>,
        args: impl IntoIterator<Item = impl Into<Word>>,
    ) -> Self {
        Self::Standard(StandardCommand {
            command: command.into(),
            args: args.into_iter().map(Into::into).collect(),
            options: CommandOptions::default(),
        })
    }

    pub fn cwd(self, cwd: impl Into<PathBuf>) -> Self {
        let cwd = cwd.into();
        self.each(&mut |options| options.cwd = Some(cwd.clone()))
    }

    /// Adds variables, as Effect's `setEnv`. The child then gets only what `env` was given,
    /// without even `PATH`, unless [`extend_env`](Self::extend_env). Windows children always get
    /// the few variables of ours that Windows programs need, as in Node.
    pub fn env(
        self,
        env: impl IntoIterator<Item = (impl Into<OsString>, impl Into<Word>)>,
    ) -> Self {
        let env: Vec<(OsString, Word)> = env
            .into_iter()
            .map(|(name, value)| (name.into(), value.into()))
            .collect();
        self.each(&mut |options| {
            let entries = env.iter().cloned();
            options
                .env
                .get_or_insert_default()
                .extend(entries.map(|(name, value)| (name, Some(value))));
        })
    }

    /// Whether the child also gets our own variables, where `env` has none of that name.
    pub fn extend_env(self, extend_env: bool) -> Self {
        self.each(&mut |options| options.extend_env = extend_env)
    }

    /// Runs the command as a script of `shell`. It must hold the whole script: a command with
    /// arguments fails to spawn.
    pub fn shell(self, shell: Shell) -> Self {
        self.each(&mut |options| options.shell = Some(shell.clone()))
    }

    /// `true` makes a process that outlives its handle, its scope and this program. Give it
    /// outputs other than `Pipe`, which break when this program ends. A Windows job object this
    /// program is in still takes the process with it if it forbids leaving it.
    pub fn detached(self, detached: bool) -> Self {
        self.each(&mut |options| options.detached = Some(detached))
    }

    pub fn windows_hide(self, windows_hide: bool) -> Self {
        self.each(&mut |options| options.windows_hide = Some(windows_hide))
    }

    pub fn kill_signal(self, kill_signal: Signal) -> Self {
        self.each(&mut |options| options.kill_signal = kill_signal)
    }

    pub fn force_kill_after(self, after: Duration) -> Self {
        self.each(&mut |options| options.force_kill_after = Some(after))
    }

    pub fn stdin(mut self, stdin: CommandInput) -> Self {
        self.first_mut().options.stdin = stdin;
        self
    }

    pub fn stdout(mut self, stdout: CommandOutput) -> Self {
        self.last_mut().options.stdout = stdout;
        self
    }

    pub fn stderr(mut self, stderr: CommandOutput) -> Self {
        self.last_mut().options.stderr = stderr;
        self
    }

    /// Runs the command, the first one of a pipeline, through another: `time`, `sudo`, `nice`.
    pub fn prefix(
        mut self,
        command: impl Into<OsString>,
        args: impl IntoIterator<Item = impl Into<Word>>,
    ) -> Self {
        let first = self.first_mut();
        let inner = std::mem::replace(&mut first.command, command.into());
        let args = args.into_iter().map(Into::into).chain([inner.into()]);
        first.args.splice(0..0, args);
        self
    }

    /// Feeds this command's stdout to `command`'s stdin.
    pub fn pipe_to(self, command: Command) -> Self {
        self.pipe_to_with(command, PipeOptions::default())
    }

    pub fn pipe_to_with(self, command: Command, options: PipeOptions) -> Self {
        Self::Piped(PipedCommand {
            left: Box::new(self),
            right: Box::new(command),
            options,
        })
    }

    fn each(mut self, apply: &mut dyn FnMut(&mut CommandOptions)) -> Self {
        fn visit(command: &mut Command, apply: &mut dyn FnMut(&mut CommandOptions)) {
            match command {
                Command::Standard(command) => apply(&mut command.options),
                Command::Piped(command) => {
                    visit(&mut command.left, apply);
                    visit(&mut command.right, apply);
                }
            }
        }
        visit(&mut self, apply);
        self
    }

    fn first_mut(&mut self) -> &mut StandardCommand {
        match self {
            Self::Standard(command) => command,
            Self::Piped(command) => command.left.first_mut(),
        }
    }

    fn last_mut(&mut self) -> &mut StandardCommand {
        match self {
            Self::Standard(command) => command,
            Self::Piped(command) => command.right.last_mut(),
        }
    }
}
