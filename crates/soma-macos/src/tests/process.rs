use std::{
    ffi::OsString,
    path::PathBuf,
    time::{Duration, Instant},
};

#[cfg(target_os = "linux")]
use crate::process::Interrupt;
use crate::{
    ExecutionStatus,
    process::{ProcessInvocation, ProcessRunner, SystemProcessRunner},
};

#[test]
fn system_runner_enforces_the_output_limit_during_ingress() {
    let invocation = ProcessInvocation::new(
        PathBuf::from("/usr/bin/yes"),
        Vec::new(),
        Duration::from_secs(2),
        32,
    );

    let output = SystemProcessRunner::default()
        .run(&invocation)
        .expect("bounded reader terminates the process");

    assert_eq!(output.status(), ExecutionStatus::OutputLimitExceeded);
    let (_, stdout, stdout_observed, stderr, stderr_observed, _) = output.into_observed_parts();
    assert!(stdout.len() + stderr.len() <= 32);
    assert!(stdout_observed + stderr_observed > 32);
}

#[test]
fn system_runner_preserves_overflow_evidence_after_a_fast_process_exits() {
    let invocation = ProcessInvocation::new(
        PathBuf::from("/usr/bin/printf"),
        vec![OsString::from("abcdefgh")],
        Duration::from_secs(2),
        3,
    );

    let output = SystemProcessRunner::default()
        .run(&invocation)
        .expect("short process output is captured");

    assert_eq!(output.status(), ExecutionStatus::OutputLimitExceeded);
    let (_, stdout, stdout_observed, stderr, stderr_observed, _) = output.into_observed_parts();
    assert_eq!(stdout.len() + stderr.len(), 3);
    assert_eq!(stdout_observed + stderr_observed, 8);
}

#[test]
fn system_runner_terminates_a_timed_out_process() {
    let invocation = ProcessInvocation::new(
        PathBuf::from("/bin/sleep"),
        vec![OsString::from("1")],
        Duration::from_millis(20),
        32,
    );

    let output = SystemProcessRunner::default()
        .run(&invocation)
        .expect("timeout kills and reaps the process");

    assert_eq!(output.status(), ExecutionStatus::TimedOut);
}

/// The readers were joined without a limit, so whoever kept a pipe open held the caller past the
/// timeout, whether the process itself had exited or had to be killed.
#[test]
fn a_pipe_held_open_by_a_stranger_does_not_outlast_the_timeout() {
    for ending in ["exit 0", "sleep 30"] {
        let invocation = ProcessInvocation::new(
            PathBuf::from("/bin/sh"),
            vec![
                OsString::from("-c"),
                OsString::from(format!("printf kept; sleep 20 & {ending}")),
            ],
            Duration::from_secs(1),
            32,
        );

        let started = Instant::now();
        let output = SystemProcessRunner::default()
            .run(&invocation)
            .expect("the wait is given up");

        assert!(started.elapsed() < Duration::from_secs(12), "{ending}");
        assert_eq!(output.status(), ExecutionStatus::TimedOut, "{ending}");
        assert_eq!(output.stdout(), b"kept", "{ending}");
    }
}

/// The process group of a tool that `interrupt` stands for, and how the tool ended.
#[cfg(target_os = "linux")]
fn group_and_status(interrupt: Interrupt, interruptible: bool) -> (u32, ExecutionStatus) {
    // The fifth field, after a name without spaces.
    let script = "read -r _ _ _ _ group _ < /proc/self/stat; echo $group; exec sleep 1";
    let invocation = ProcessInvocation::new(
        PathBuf::from("/bin/sh"),
        vec![OsString::from("-c"), OsString::from(script)],
        Duration::from_secs(20),
        32,
    )
    .interruptible(interruptible);
    let output = SystemProcessRunner { interrupt }
        .run(&invocation)
        .expect("it runs");
    let group = String::from_utf8_lossy(output.stdout()).trim().to_owned();
    (group.parse().unwrap_or(0), output.status())
}

/// Ctrl-C reached the tools too, so a creation or a removal was cut in half, and nothing ended the
/// command a run waited for so that its container could be deleted.
#[cfg(target_os = "linux")]
#[test]
fn an_interrupt_ends_a_guest_command_and_leaves_the_other_tools_to_finish() {
    let raised = Interrupt {
        watched: || true,
        raised: || true,
    };
    let finished = ExecutionStatus::Exited { code: 0 };

    let (shared, status) = group_and_status(Interrupt::default(), true);
    assert_eq!(status, finished);
    let (own, status) = group_and_status(raised, false);
    assert_eq!(status, finished, "a removal was cut short");
    assert_ne!(own, shared, "the terminal's Ctrl-C reaches it");

    let (_, status) = group_and_status(raised, true);
    assert_eq!(status, ExecutionStatus::Signaled);
}
