use std::time::{Duration, Instant};

use crate::{FileRequest, GuestCommand, PtyRequest};

const HANDSHAKE_BUDGET: Duration = Duration::from_secs(10);
const REPAIR_BUDGET: Duration = Duration::from_secs(5);
// One filesystem request moves at most one bounded chunk, so the budget covers the guest
// touching its disk once. The one request that is any amount of work has its own budget below.
const FILE_BUDGET: Duration = Duration::from_secs(10);
/// How long the guest may take over one recursive remove, which is as much work as the tree is
/// large and which no guest API level reports the progress of.
///
/// It is the longest a command may run, because the caller asks for the same work either way.
/// Whoever waits on the host for a file operation adds this to its own ceiling.
pub const RECURSIVE_REMOVE_BUDGET: Duration = Duration::from_hours(1);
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

pub(super) fn file_request(request: &FileRequest) -> Instant {
    after(match request {
        FileRequest::Remove {
            recursive: true, ..
        } => RECURSIVE_REMOVE_BUDGET,
        _ => FILE_BUDGET,
    })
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

    /// The guest removes the whole tree inside one request, whatever its API level.
    #[test]
    fn only_a_recursive_remove_is_given_the_time_its_tree_takes() {
        let remove = |recursive| FileRequest::Remove {
            path: b"/build".to_vec().into(),
            recursive,
        };
        let asked = Instant::now();
        assert!(file_request(&remove(true)) >= asked + RECURSIVE_REMOVE_BUDGET);
        assert!(file_request(&remove(false)) < asked + FILE_BUDGET * 2);
    }

    #[test]
    fn execute_budget_is_command_timeout_plus_delivery_grace() {
        let command =
            GuestCommand::new(b"/bin/true".to_vec(), vec![], 275, 1).expect("bounded command");

        assert_eq!(command_budget(&command), Duration::from_millis(10_275));
    }
}
