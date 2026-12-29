//! What only shows from outside: most tests below run a helper, an ignored test of its own, as a
//! program that uses the spawner.

use std::io::Read as _;
use std::process::{Command as StdCommand, Stdio};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::CloseHandle;
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_BREAKAWAY_OK,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectExtendedLimitInformation, SetInformationJobObject,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
};

use super::*;

fn helper(name: &str) -> StdCommand {
    let mut command = StdCommand::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", &format!("process::tests::windows::{name}")])
        .args(["--ignored", "--nocapture"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command
}

/// Runs for about `seconds`, holding every handle it is given.
fn daemon(seconds: u32) -> Command {
    Command::make("ping", ["-n", &(seconds + 1).to_string(), "127.0.0.1"])
}

fn silent(command: Command) -> Command {
    command
        .stdin(CommandInput::Ignore)
        .stdout(CommandOutput::Ignore)
        .stderr(CommandOutput::Ignore)
}

#[test]
fn a_program_ends_while_what_it_ran_still_holds_the_pipe() {
    let started = Instant::now();
    let status = helper("read_what_a_daemon_holds").status().unwrap();
    assert!(status.success());
    assert!(started.elapsed() < Duration::from_secs(15));
}

#[test]
#[ignore = "a helper"]
fn read_what_a_daemon_holds() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let command = script("", "echo done& start /b ping -n 30 127.0.0.1");
        assert_eq!(SPAWNER.lines(&command).await.unwrap()[0], "done");

        let command = daemon(30).detached(true);
        let mut handle = SPAWNER.spawn(&command, &Scope::new()).await.unwrap();
        let mut stdout = handle.stdout.take().unwrap();
        // Reads past what `ping` has printed, into a wait for more.
        let mut output = Vec::new();
        let reading = stdout.read_to_end(&mut output);
        let _ = tokio::time::timeout(Duration::from_millis(500), reading).await;
    });
}

#[test]
fn a_child_does_not_hold_the_outputs_of_the_program_that_ran_it() {
    let started = Instant::now();
    let mut program = helper("start_a_silent_daemon")
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut output = String::new();
    let mut stdout = program.stdout.take().unwrap();
    stdout.read_to_string(&mut output).unwrap();
    assert!(program.wait().unwrap().success());
    assert!(started.elapsed() < Duration::from_secs(15));
    assert!(output.contains("inherited"), "{output}");
}

#[test]
#[ignore = "a helper"]
fn start_a_silent_daemon() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let command = silent(daemon(30).detached(true));
        SPAWNER.spawn(&command, &Scope::new()).await.unwrap();
        // `Inherit` still reaches our own stdout.
        let command = script("", "echo inherited").stdout(CommandOutput::Inherit);
        assert_eq!(SPAWNER.exit_code(&command).await.unwrap(), 0);
    });
}

#[test]
fn a_detached_process_outlives_a_job_that_ends_with_the_program() {
    let marker = std::env::temp_dir().join(format!("rsfx-job-{}", std::process::id()));
    let _ = std::fs::remove_file(&marker);
    let status = helper("start_a_daemon_in_a_job")
        .env("RSFX_MARKER", &marker)
        .status()
        .unwrap();
    assert!(status.success());
    assert!(!marker.exists(), "the program ended first");

    let deadline = Instant::now() + Duration::from_secs(15);
    while !marker.exists() {
        assert!(Instant::now() < deadline, "the job took it");
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = std::fs::remove_file(&marker);
}

#[test]
#[ignore = "a helper"]
fn start_a_daemon_in_a_job() {
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags =
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_BREAKAWAY_OK;
    // SAFETY: `limits` is what the information class names. The job's only handle closes when this
    // process ends, which kills what is in it.
    unsafe {
        let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        let size = size_of_val(&limits) as u32;
        let limits = std::ptr::from_ref(&limits).cast();
        let set = SetInformationJobObject(job, JobObjectExtendedLimitInformation, limits, size);
        assert_ne!(set, 0);
        assert_ne!(AssignProcessToJobObject(job, GetCurrentProcess()), 0);
    }
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let command = script(
            "",
            "ping -n 4 127.0.0.1 >nul & echo alive>\"%RSFX_MARKER%\"",
        );
        let command = silent(command.detached(true));
        SPAWNER.spawn(&command, &Scope::new()).await.unwrap();
    });
}

/// Windows gives a pid away only when no handle to its process is left.
fn is_reserved(pid: ProcessId) -> bool {
    // SAFETY: it takes no memory of ours, and what it opens is closed.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        !process.is_null() && CloseHandle(process) != 0
    }
}

#[tokio::test]
async fn a_kill_in_progress_reserves_the_pid() {
    let scope = Scope::new();
    // Silent, because a pipe we hold open reserves the pid of the process at its other end too.
    let command = silent(daemon(30));
    let handle = SPAWNER.spawn(&command, &scope).await.unwrap();
    let pid = handle.pid();
    let mut kill = std::pin::pin!(handle.kill());
    tokio::select! {
        biased;
        _ = &mut kill => panic!("it waits for `taskkill`"),
        () = std::future::ready(()) => {}
    }
    // `taskkill` ends it, and the exit is seen, while the kill still waits for `taskkill`.
    handle.exit_status().await.unwrap();
    for _ in 0..20 {
        assert!(is_reserved(pid));
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    kill.await.unwrap();
}
