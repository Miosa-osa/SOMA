//! The one thread that owns a tool's lifetime: deadline, termination, and reaping.
//!
//! Signalling and reaping happen in this thread only and in that exact order, so no signal can
//! ever reach a process-group identifier the caller has already released.
//! The leader's exit is observed without reaping it, and the zombie is reaped only after the
//! caller has released the supervisor, because the zombie is what keeps the identifier reserved.
//! The thread is bounded by construction: it waits at most until the deadline, then spends at
//! most the termination and force graces before it reports.
//! Reaping is the one step that can outlast those bounds, when the kernel cannot kill the leader,
//! so the caller joins this thread only after a report that saw the leader exit.
//! Every exit path forces the group once, including the leader's own normal exit, so a
//! descendant that kept an inherited pipe can never outlive the invocation or block its feed.

use std::process::Child;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::thread;
use std::time::{Duration, Instant};

use super::group::{Group, Leader, Signal};

/// One bounded wait between exit polls.
const EXIT_POLL: Duration = Duration::from_millis(5);

/// How one supervised tool ended.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Supervised {
    /// The exit code, or `None` when the tool was killed or signalled.
    pub(crate) exit_code: Option<i32>,
    /// Whether the supervisor had to terminate the group instead of observing a normal exit.
    pub(crate) terminated: bool,
    /// Whether the leader was seen to exit, so reaping it cannot block.
    pub(crate) leader_exited: bool,
}

/// A handle to the supervising thread.
pub(crate) struct Supervisor {
    outcome: Receiver<Supervised>,
    retry: Sender<()>,
    handle: thread::JoinHandle<()>,
}

impl Supervisor {
    /// Takes ownership of the child and supervises it until it ends or the deadline passes.
    ///
    /// `requests` is the cancellation channel: any message on it, from the caller's feed
    /// failure or from a reader that overflowed its capture ceiling, terminates the group.
    pub(crate) fn start(
        child: Child,
        group: Group,
        deadline: Instant,
        graces: (Duration, Duration),
        requests: Receiver<()>,
    ) -> Self {
        let (report, outcome) = mpsc::channel();
        let (retry, retries) = mpsc::channel();
        let handle = thread::spawn(move || {
            let caller = Caller {
                requests,
                report,
                retries,
            };
            supervise(child, group, deadline, graces, &caller);
        });
        Self {
            outcome,
            retry,
            handle,
        }
    }

    /// Collects the outcome, waiting no longer than `until`.
    ///
    /// The leader stays unreaped until [`Supervisor::release`].
    pub(crate) fn finish(&self, until: Instant) -> Option<Supervised> {
        let remaining = until.saturating_duration_since(Instant::now());
        self.outcome.recv_timeout(remaining).ok()
    }

    /// Forces the group once more, from the thread that still holds the unreaped leader.
    pub(crate) fn force(&self) {
        let _ = self.retry.send(());
    }

    /// Lets the thread reap the leader, and joins it when that reap is known not to block.
    ///
    /// A thread that never reported, or that reported a leader it could not see exit, is
    /// detached instead: it may wait on an unkillable process for as long as that process
    /// lives, and the caller's bound must not depend on it.
    pub(crate) fn release(self, collected: Option<Supervised>) {
        drop(self.retry);
        if collected.is_some_and(|supervised| supervised.leader_exited) {
            let _ = self.handle.join();
        }
    }
}

/// The supervising thread's three channels to the caller.
struct Caller {
    /// Cancellation requests; any message, or a closed channel, terminates the group.
    requests: Receiver<()>,
    /// Where the one outcome is reported.
    report: Sender<Supervised>,
    /// Requests to force the group again; closing it releases the leader for reaping.
    retries: Receiver<()>,
}

fn supervise(
    mut child: Child,
    group: Group,
    deadline: Instant,
    graces: (Duration, Duration),
    caller: &Caller,
) {
    let Caller {
        requests,
        report,
        retries,
    } = caller;
    let (term_grace, kill_grace) = graces;
    let mut terminated = false;
    let mut observed = loop {
        match group.leader(&mut child) {
            Leader::Running => {}
            settled => break settled,
        }
        if !matches!(requests.try_recv(), Err(TryRecvError::Empty)) || Instant::now() >= deadline {
            terminated = true;
            group.signal(Signal::Terminate);
            let mut settled = await_exit(&mut child, group, term_grace);
            if settled == Leader::Running {
                group.signal(Signal::Force);
                settled = await_exit(&mut child, group, kill_grace);
            }
            break settled;
        }
        thread::sleep(EXIT_POLL);
    };
    // A leader that is running or an unreaped zombie still reserves the group identifier, so
    // forcing the group here can only reach the tool and its descendants. A descendant that
    // kept an inherited pipe dies with it, so a caller blocked writing standard input fails at
    // once. An unobservable leader proves nothing about the identifier and is never signalled.
    if observed != Leader::Unknown {
        group.signal(Signal::Force);
    }
    if observed == Leader::Running {
        // Only a leader the kernel cannot kill gets here; its exit is reported as unknown.
        observed = Leader::Unknown;
    }
    let _ = report.send(Supervised {
        exit_code: match observed {
            Leader::Exited(code) => code,
            Leader::Running | Leader::Unknown => None,
        },
        terminated: terminated || observed == Leader::Unknown,
        leader_exited: matches!(observed, Leader::Exited(_)),
    });
    // The caller may ask for the group to be forced again while it collects output. The zombie
    // is held until the caller lets go, so those requests are as safe as the one above.
    while retries.recv().is_ok() {
        if observed != Leader::Unknown {
            group.signal(Signal::Force);
        }
    }
    let _ = child.wait();
}

fn await_exit(child: &mut Child, group: Group, grace: Duration) -> Leader {
    let until = Instant::now() + grace;
    loop {
        match group.leader(child) {
            Leader::Running if Instant::now() < until => thread::sleep(EXIT_POLL),
            settled => return settled,
        }
    }
}
