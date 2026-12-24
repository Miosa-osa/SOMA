//! What the output loop does when the bound it was waiting on has passed and nothing was killed.

use std::time::Instant;

/// The five things a passed bound can mean.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Lapse {
    /// The command is over and everything its group wrote was delivered.
    Done,
    /// The child has exited and bytes owed to the caller are still in a pipe.
    ReadOn,
    /// The child has exited and a member of its group still holds a pipe.
    WaitOn,
    /// The child has exited and its group was just found to hold no pipe any more. Nothing in
    /// the group can write from here on, so what the pipes hold at this moment is the last of
    /// the command's output: the caller counts it as owed and asks again.
    LetGo,
    /// The deadline, with the command still running, writing, or owed its own output.
    TimedOut,
}

/// Decides what a passed bound means for a command whose child has `exited` or not and is
/// `owed` output left in its pipes or not.
///
/// `let_go` says that an earlier answer was [`Lapse::LetGo`] and the caller has counted what
/// the pipes held then. Only after that is an empty count the end of the command: a count
/// taken while a member still held a pipe says nothing about what that member wrote later.
///
/// `held` says whether the child's group still holds a pipe. It is asked only when nothing is
/// owed and the group has not let go yet, since answering reads the process table.
pub(super) fn lapse(
    exited: bool,
    owed: bool,
    let_go: bool,
    deadline: Instant,
    held: impl FnOnce() -> bool,
) -> Lapse {
    let in_time = Instant::now() < deadline;
    match (exited, owed, in_time) {
        (true, true, true) => Lapse::ReadOn,
        (true, false, _) if let_go => Lapse::Done,
        (true, false, _) if !held() => Lapse::LetGo,
        (true, false, true) => Lapse::WaitOn,
        _ => Lapse::TimedOut,
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::{Lapse, lapse};

    #[test]
    fn a_group_that_let_go_is_done_only_after_what_it_left_was_counted_and_read() {
        let later = Instant::now() + Duration::from_secs(60);
        let past = Instant::now();
        let unasked = || -> bool { panic!("the process table was read") };
        // Nothing owed from the count at the exit, and nobody holds a pipe: that count is
        // older than what a member wrote since, so this is not the end yet.
        assert_eq!(lapse(true, false, false, later, || false), Lapse::LetGo);
        assert_eq!(lapse(true, false, false, past, || false), Lapse::LetGo);
        // The count after the group let go is the one that ends the command, in time or not.
        assert_eq!(lapse(true, true, true, later, unasked), Lapse::ReadOn);
        assert_eq!(lapse(true, false, true, later, unasked), Lapse::Done);
        assert_eq!(lapse(true, false, true, past, unasked), Lapse::Done);
        // Output still in the pipes at the deadline was not delivered: a timeout, not a zero.
        assert_eq!(lapse(true, true, true, past, unasked), Lapse::TimedOut);
        assert_eq!(lapse(true, false, false, later, || true), Lapse::WaitOn);
        assert_eq!(lapse(true, false, false, past, || true), Lapse::TimedOut);
        assert_eq!(lapse(false, false, false, past, unasked), Lapse::TimedOut);
    }
}
