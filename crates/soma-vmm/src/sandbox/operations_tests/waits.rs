//! That whoever waits for an operation of a session outlasts the wait inside it.

use std::time::Duration;

use soma_guest::FLUSH_BUDGET;

use super::super::{BOOT_DEADLINE, EXIT_GRACE, ceiling, command_ceiling};
use super::command;
use crate::control::{FILE_CONTROL_CEILING, file_work};

#[test]
fn everyone_who_waits_for_a_recursive_remove_outwaits_the_guest() {
    let work = |recursive| {
        file_work(&soma::FileOperation::Remove {
            path: b"/build".to_vec(),
            recursive,
        })
    };
    // The worker's own request to the guest may be in front of this one.
    let inside = soma_guest::RECURSIVE_REMOVE_BUDGET + ceiling::OWN_REQUEST;
    assert!(ceiling::FILE + work(true) > inside);
    assert!(FILE_CONTROL_CEILING + work(true) > ceiling::FILE + work(true));
    assert_eq!(work(false), Duration::ZERO);
}

/// A memory read behind the worker's own request gave a healthy sandbox up after five seconds.
#[test]
fn every_wait_for_a_ready_session_outlasts_the_workers_own_request() {
    // A guest that is only slow has minutes, and a vCPU as long to leave as under a checkpoint.
    assert!(ceiling::OWN_EXCHANGE >= Duration::from_mins(1));
    assert!(ceiling::PAUSE_GRACE >= Duration::from_secs(15));
    let own = ceiling::OWN_EXCHANGE + ceiling::PAUSE_GRACE;
    let command_time = Duration::from_millis(u64::from(command().timeout_millis()));
    for (wait, work) in [
        (ceiling::MEMORY, Duration::from_secs(5)),
        (ceiling::PAUSE, BOOT_DEADLINE),
        (ceiling::FILE, Duration::from_secs(120)),
        (
            ceiling::PTY,
            Duration::from_millis(u64::from(soma::MAX_PTY_WAIT_MILLIS)),
        ),
        // A change of the workspace may have to be undone, which flushes or mounts again.
        (
            ceiling::WORKSPACE,
            FLUSH_BUDGET * 2 + ceiling::PAUSE_GRACE + ceiling::LAST_PAUSE_GRACE,
        ),
        (
            ceiling::SUSPEND,
            FLUSH_BUDGET + ceiling::LAST_PAUSE_GRACE + ceiling::SUSPEND_CAPTURE,
        ),
        (ceiling::STOP, FLUSH_BUDGET + EXIT_GRACE),
        (ceiling::ABORT, EXIT_GRACE),
        (command_ceiling(&command()), command_time),
    ] {
        assert!(wait > own + work, "{wait:?} for {work:?}");
    }
}
