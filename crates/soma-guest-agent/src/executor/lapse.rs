//! What the output loop does when the bound it was waiting on has passed and nothing was killed.

use std::time::Instant;

/// The four things a passed bound can mean.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Lapse {
    /// The command is over and everything it wrote was delivered.
    Done,
    /// The child has exited and bytes it left in a pipe are still to be read.
    ReadOn,
    /// The child has exited and a member of its group still holds a pipe.
    WaitOn,
    /// The deadline, with the command still running, writing, or owed its own output.
    TimedOut,
}

/// Decides what a passed bound means for a command whose child has `exited` or not and is
/// `owed` output it left in its pipes or not.
///
/// `held` says whether the child's group still holds a pipe. It is asked only when nothing is
/// owed, since answering reads the process table.
pub(super) fn lapse(
    exited: bool,
    owed: bool,
    deadline: Instant,
    held: impl FnOnce() -> bool,
) -> Lapse {
    let in_time = Instant::now() < deadline;
    match (exited, owed, in_time) {
        (true, true, true) => Lapse::ReadOn,
        (true, false, _) if !held() => Lapse::Done,
        (true, false, true) => Lapse::WaitOn,
        _ => Lapse::TimedOut,
    }
}
