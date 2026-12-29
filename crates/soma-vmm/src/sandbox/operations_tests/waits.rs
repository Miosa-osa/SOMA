//! That whoever waits for an operation of a session outlasts the wait inside it.

use std::time::Duration;

use soma_guest::FLUSH_BUDGET;

use super::super::{BOOT_DEADLINE, EXIT_GRACE, ceiling, command_ceiling};
use super::command;
use crate::control::{FILE_CONTROL_CEILING, file_work};

#[test]
fn everyone_who_waits_for_a_file_operation_of_any_size_outwaits_the_guest() {
    use soma::FileOperation as File;
    let path = || b"/build".to_vec();
    let remove = |recursive| File::Remove {
        path: path(),
        recursive,
    };
    // The worker's own request to the guest may be in front of this one.
    let inside = soma_guest::FILE_WORK_BUDGET + ceiling::OWN_REQUEST;
    for long in [
        remove(true),
        File::Write {
            path: path(),
            bytes: Vec::new(),
        },
        File::WriteRange {
            path: path(),
            offset: 0,
            create: false,
            shorten: false,
            bytes: Vec::new(),
        },
        File::Replace {
            path: path(),
            bytes: Vec::new(),
        },
        File::SetMode {
            path: path(),
            mode: 0o644,
        },
        File::Rename {
            path: path(),
            to: path(),
        },
    ] {
        let work = file_work(&long);
        assert!(ceiling::FILE + work > inside, "{long:?}");
        assert!(FILE_CONTROL_CEILING + work > ceiling::FILE + work);
    }
    assert_eq!(file_work(&remove(false)), Duration::ZERO);
    assert!(ceiling::FILE > soma_guest::FILE_READ_BUDGET + ceiling::OWN_REQUEST);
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
