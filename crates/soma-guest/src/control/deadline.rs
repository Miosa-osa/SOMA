use std::time::{Duration, Instant};

use crate::{FileRequest, GuestCommand, PtyRequest};

const HANDSHAKE_BUDGET: Duration = Duration::from_secs(10);
const REPAIR_BUDGET: Duration = Duration::from_secs(5);
// A filesystem request that only looks, or that makes or removes one empty thing, touches the
// disk once. The ones that are any amount of work have their own budget below.
const FILE_BUDGET: Duration = Duration::from_secs(10);
/// How long the guest may take over one file operation that is as much work as what it names is
/// large, and that no guest API level reports the progress of.
///
/// A recursive remove takes the whole tree away. A write, a change of mode and a rename copy the
/// whole file first when it is one of the image and was never changed: the guest's root is an
/// overlay, and it copies before the open, the change or the rename returns, however few bytes
/// the request carries.
///
/// It is the longest a command may run, because the caller asks for the same work either way.
/// Whoever waits on the host for a file operation adds this to its own ceiling. The records of one
/// transfer share it, so the guest's time ends before theirs.
pub const FILE_WORK_BUDGET: Duration = Duration::from_hours(1);
/// How long all the records of one read may take together.
///
/// Each record has the short budget of a request that only looks, and a guest that answers every one
/// of them just in time, or a few bytes at a time, would otherwise hold the host for hours. Whoever
/// waits on the host for a read waits longer, with room for the probe that may come before it.
pub const FILE_READ_BUDGET: Duration = Duration::from_secs(100);
/// How long the guest may take over a request it answers only once its filesystems are flushed: a
/// shutdown, a suspension, and a mount or unmount of the workspace.
///
/// Agents of every Generation flush first and answer after, and a large guest may hold 4 GiB that
/// was never written, so this covers that much at about 14 MiB a second. It is also how long a
/// guest that never answers is waited for. Whoever waits for such a request adds to this.
pub const FLUSH_BUDGET: Duration = Duration::from_mins(5);
/// How long after a command's own timeout the host still reads its report.
///
/// The time starts before the request is written, and a session that gives up here is lost with
/// its Instance. So it also covers the request's own way in, and a guest whose vCPU the host
/// scheduler holds back for seconds around the deadline. The guest agent gives up on delivering
/// sooner than this, and whoever waits for the exchange waits longer.
pub const EXECUTE_DELIVERY_GRACE: Duration = Duration::from_secs(10);
// A terminal read is the one request that waits on purpose, so its deadline is the wait the
// caller asked for plus the grace a command's report gets. Every other terminal request is an
// `ioctl` or one bounded write, which is why they share the fixed budget below.
const PTY_BUDGET: Duration = Duration::from_secs(10);
const PTY_DELIVERY_GRACE: Duration = EXECUTE_DELIVERY_GRACE;

pub(super) fn handshake() -> Instant {
    after(HANDSHAKE_BUDGET)
}

pub(super) fn repair() -> Instant {
    after(REPAIR_BUDGET)
}

pub(super) fn execute(command: &GuestCommand) -> Instant {
    after(command_budget(command))
}

pub(super) fn file() -> Instant {
    after(FILE_BUDGET)
}

/// The one deadline of all the records of a read.
pub(super) fn file_read() -> Instant {
    after(FILE_READ_BUDGET)
}

pub(super) fn file_request(request: &FileRequest) -> Instant {
    after(match request {
        FileRequest::Remove {
            recursive: true, ..
        }
        | FileRequest::Write { .. }
        | FileRequest::SetMode { .. }
        | FileRequest::Rename { .. } => FILE_WORK_BUDGET,
        _ => FILE_BUDGET,
    })
}

/// The one deadline of a transfer whose first record may copy the whole file.
pub(super) fn file_work() -> Instant {
    after(FILE_WORK_BUDGET)
}

pub(super) fn pty(request: &PtyRequest) -> Instant {
    let budget = match request {
        PtyRequest::Read { wait_millis } => Duration::from_millis(u64::from(*wait_millis))
            .checked_add(PTY_DELIVERY_GRACE)
            .unwrap_or(Duration::MAX),
        _ => PTY_BUDGET,
    };
    after(budget)
}

pub(super) fn flush() -> Instant {
    after(FLUSH_BUDGET)
}

fn command_budget(command: &GuestCommand) -> Duration {
    command_budget_with_grace(command, EXECUTE_DELIVERY_GRACE)
}

fn command_budget_with_grace(command: &GuestCommand, grace: Duration) -> Duration {
    Duration::from_millis(u64::from(command.timeout_millis()))
        .checked_add(grace)
        .unwrap_or(Duration::MAX)
}

pub(super) fn after(budget: Duration) -> Instant {
    let now = Instant::now();
    now.checked_add(budget).unwrap_or(now)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stage_budgets_are_explicit_liveness_ceilings() {
        assert_eq!(HANDSHAKE_BUDGET, Duration::from_secs(10));
        assert_eq!(REPAIR_BUDGET, Duration::from_secs(5));
        assert_eq!(FILE_BUDGET, Duration::from_secs(10));
        assert_eq!(EXECUTE_DELIVERY_GRACE, Duration::from_secs(10));
        assert_eq!(PTY_BUDGET, Duration::from_secs(10));
        assert_eq!(PTY_DELIVERY_GRACE, Duration::from_secs(10));
    }

    /// The guest removes the whole tree, or copies the whole file, inside one request, whatever its
    /// API level.
    #[test]
    fn only_a_request_that_is_any_amount_of_work_is_given_the_time_it_takes() {
        let path: Box<[u8]> = b"/build".to_vec().into();
        let remove = |recursive| FileRequest::Remove {
            path: b"/build".to_vec().into(),
            recursive,
        };
        let asked = Instant::now();
        for long in [
            remove(true),
            FileRequest::Write {
                path: path.clone(),
                offset: 0,
                create: false,
                shorten: false,
                bytes: Box::default(),
            },
            FileRequest::SetMode {
                path: path.clone(),
                mode: 0o644,
            },
            FileRequest::Rename {
                path: path.clone(),
                to: path.clone(),
            },
        ] {
            assert!(file_request(&long) >= asked + FILE_WORK_BUDGET, "{long:?}");
        }
        for short in [remove(false), FileRequest::Stat { path }] {
            assert!(file_request(&short) < asked + FILE_BUDGET * 2, "{short:?}");
        }
    }

    #[test]
    fn execute_budget_is_command_timeout_plus_delivery_grace() {
        let command =
            GuestCommand::new(b"/bin/true".to_vec(), vec![], 275, 1).expect("bounded command");

        assert_eq!(command_budget(&command), Duration::from_millis(10_275));
    }
}
