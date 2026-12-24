//! The drain after a deadline leaves the terminal report inside the host's delivery grace.

use std::time::{Duration, Instant};

use soma_guest::TerminalStatus;

use super::super::{REAP_BUDGET, TIMEOUT_DRAIN};
use super::{command, run};

/// What the drain and the reap after a deadline may take together: a quarter of the second for
/// which a host built before the delivery grace was raised still reads the report.
const AFTER_A_DEADLINE: Duration = Duration::from_millis(250);

#[test]
fn a_pipe_held_outside_the_group_cannot_delay_the_report_past_the_delivery_grace() {
    // `setsid` moves the sleeper out of the command's group, so killing the group leaves it
    // holding the command's stdout. Before the drain after a deadline was bounded by
    // `TIMEOUT_DRAIN`, this waited the whole `KILL_GRACE` and the terminal report missed the
    // agent's delivery deadline of then, half a second, which lost the Instance.
    let timeout = Duration::from_millis(200);
    let started = Instant::now();
    let (completion, _) = run(&command(
        "/bin/sh",
        &["-c", "(setsid /bin/sleep 3 &); /bin/sleep 30"],
        200,
        1,
    ));
    let elapsed = started.elapsed();

    assert_eq!(completion.status, TerminalStatus::TimedOut);
    assert!(
        elapsed < timeout + AFTER_A_DEADLINE,
        "the report must leave room inside the delivery grace, took {elapsed:?}"
    );
    // The worst case after a deadline, a drain and then a reap that both run to their bounds,
    // still leaves most of that second for the report itself.
    assert!(TIMEOUT_DRAIN + REAP_BUDGET <= AFTER_A_DEADLINE);
}
