//! What becomes of a child whose status was refused after it executed.

use std::{
    os::fd::{FromRawFd as _, OwnedFd},
    process::Command,
};

use super::*;

/// A ledger that owns a child running `script`.
#[expect(
    clippy::zombie_processes,
    reason = "the ledger reaps it through its pidfd"
)]
fn ledger_of(script: &str) -> JailLedger {
    let child = Command::new("/bin/sh")
        .args(["-c", script])
        .spawn()
        .expect("child");
    let pid = i32::try_from(child.id()).expect("pid");
    // SAFETY: `pidfd_open` takes a pid and zero flags, and has no memory precondition.
    let descriptor = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
    let descriptor = i32::try_from(descriptor).expect("descriptor");
    assert!(descriptor >= 0, "pidfd_open: errno {}", errno());
    // SAFETY: `pidfd_open` just returned this descriptor, so nothing else owns it.
    let pidfd = unsafe { OwnedFd::from_raw_fd(descriptor) };
    let mut ledger = JailLedger::new(format!("soma-refused-{pid}"), PathBuf::from("/nonexistent"));
    ledger.record_child(pid, pidfd);
    ledger
}

const REFUSED: LaunchError = LaunchError::Report(0);

#[test]
fn a_refused_child_that_still_runs_is_killed_first_and_its_refusal_is_kept() {
    let mut ledger = ledger_of("exec sleep 30");
    assert_eq!(died_or(&mut ledger, REFUSED), REFUSED);
    let pidfd = ledger.pidfd().expect("pidfd");
    assert_eq!(
        wait_exit(pidfd, Instant::now() + STATUS_SETTLE),
        Err(WaitError::AlreadyReaped),
        "the refusal was returned with the child still there"
    );
}

#[test]
fn a_child_that_ended_by_itself_is_reported_with_its_own_reason() {
    for (script, reason) in [
        ("exit 7", ExitReason::Exited(7)),
        (
            "kill -KILL $$",
            ExitReason::Signaled {
                signal: libc::SIGKILL,
                core_dumped: false,
            },
        ),
    ] {
        let mut ledger = ledger_of(script);
        std::thread::sleep(STATUS_SETTLE);
        assert_eq!(died_or(&mut ledger, REFUSED), LaunchError::Died(reason));
    }
}
