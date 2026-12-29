//! The egress window a machine host shuts by itself.
//!
//! A host answers one request at a time, and a command is answered inline, so a deny sent over
//! the host's socket waits for whatever command is running: a window that was meant to last ten
//! seconds stayed open for as long as the command did. Nothing in this module waits for the
//! serve loop.
//!
//! - Every open arms a deadline in this process. When it passes, a thread that holds no machine
//!   asks the broker to deny, over a connection of its own, and keeps asking until the broker
//!   answers. No caller has to be alive, and no request has to arrive.
//! - A close is answered on a second socket beside the host's own ([`door`]), by another such
//!   thread, so a caller's close lands while a command runs.
//!
//! An open does not say how long its window is, so the deadline is the longest window any caller
//! may record ([`CEILING`]); the caller's own, shorter time is kept by its close, which the door
//! serves at once. A machine whose window could not be shut this way is not opened at all.
//!
//! A host built before this module has no door. A close for its machine finds none and is sent to
//! the host's socket, where it waits behind the command as it always did, so the two guarantees
//! above hold for machines launched by this build and for no others.

mod door;
mod reopen;

use std::{
    os::unix::net::{UnixListener, UnixStream},
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError},
    thread,
    time::{Duration, Instant},
};

use soma::InstanceId;

use super::{channel, wire::Answer};
use crate::{
    EgressSetFailure, EgressSetOutcome, EgressSetRequest,
    backend::kvm::{KvmBackend, egress::Deny},
};

pub(super) use door::{knock, path as door_path};

/// The longest a window stays open on this host, whatever its caller does afterwards.
///
/// It is the longest time a caller may ask a window for (fifteen minutes, ADR 0096), and it runs
/// from the broker's answer, which is after the caller recorded its own. So the caller's close
/// always comes first, and this one is for the caller that never sends it.
pub(super) const CEILING: Duration = crate::MAX_EGRESS_WINDOW;
/// How long the watch waits before it asks again for a deny the broker did not confirm.
const RETRY: Duration = Duration::from_secs(1);

/// What shuts one machine's window without the thread that serves the machine.
pub(super) struct Watch {
    shared: Arc<Shared>,
    /// Whether the deadline thread runs. Without it, and without the door, nothing is opened.
    kept: bool,
    door: Mutex<Option<door::Door>>,
    /// The host's own socket and Instance, which name the door.
    named: (PathBuf, InstanceId),
    ceiling: Duration,
}

struct Shared {
    /// The right to change the rules, and what denies them. Held across every exchange with the
    /// broker, the serve loop's included, so a deny and an open are never interleaved.
    turn: Mutex<Option<Deny>>,
    state: Mutex<State>,
    changed: Condvar,
}

#[derive(Default)]
struct State {
    /// When the egress must be denied: the end of the open window, or now for a deny still owed.
    due: Option<Instant>,
    /// The open window and its end, until it is shut or somebody asks for that.
    open: Option<(EgressSetRequest, Instant)>,
    /// A deny landed that the serve loop has not yet seen.
    shut: bool,
    ended: bool,
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Shared {
    /// Asks the broker to deny, and records what it answered.
    ///
    /// With `only_when_due` the deny is the deadline's, and is dropped when the window it was
    /// armed for was shut, or replaced by a later one, while this waited for its turn.
    fn deny(&self, only_when_due: bool) -> Result<EgressSetOutcome, EgressSetFailure> {
        let mut turn = locked(&self.turn);
        let lapsed = locked(&self.state)
            .due
            .is_some_and(|due| due <= Instant::now());
        let deny = turn.as_mut().ok_or(EgressSetFailure::NotWindowed)?;
        if only_when_due && !lapsed {
            return Err(EgressSetFailure::Unavailable);
        }
        let answer = deny();
        let mut state = locked(&self.state);
        state.open = None;
        match answer {
            Ok(outcome) if !outcome.open => {
                state.due = None;
                state.shut = true;
            }
            // No bundle of this machine is active, so none is open.
            Err(EgressSetFailure::NotActive) => state.due = None,
            // Not confirmed: the egress may be open, so it is owed a deny until one lands.
            _ => state.due = Some(Instant::now() + RETRY),
        }
        drop(state);
        self.changed.notify_all();
        answer
    }

    /// Denies at each deadline, for as long as the host serves its machine.
    fn keep(&self) {
        let mut state = locked(&self.state);
        while !state.ended {
            let wait = state
                .due
                .map(|due| due.saturating_duration_since(Instant::now()));
            state = match wait {
                None => self
                    .changed
                    .wait(state)
                    .unwrap_or_else(PoisonError::into_inner),
                Some(wait) if !wait.is_zero() => {
                    self.changed
                        .wait_timeout(state, wait)
                        .unwrap_or_else(PoisonError::into_inner)
                        .0
                }
                Some(_) => {
                    drop(state);
                    let _retried = self.deny(true);
                    locked(&self.state)
                }
            };
        }
    }
}

impl Watch {
    /// Starts watching the machine `deny` denies; `None` is a machine that holds no window.
    ///
    /// `socket` is the host's own, which names the door beside it.
    pub(super) fn start(socket: &Path, instance: &InstanceId, deny: Option<Deny>) -> Self {
        Self::with_ceiling(socket, instance, deny, CEILING)
    }

    pub(super) fn with_ceiling(
        socket: &Path,
        instance: &InstanceId,
        deny: Option<Deny>,
        ceiling: Duration,
    ) -> Self {
        let windowed = deny.is_some();
        let shared = Arc::new(Shared {
            turn: Mutex::new(deny),
            state: Mutex::default(),
            changed: Condvar::new(),
        });
        let keeper = Arc::clone(&shared);
        let kept = windowed
            && thread::Builder::new()
                .name("soma-egress-watch".to_owned())
                .spawn(move || keeper.keep())
                .is_ok();
        let watch = Self {
            shared,
            kept,
            door: Mutex::new(None),
            named: (socket.to_path_buf(), instance.clone()),
            ceiling,
        };
        let _served = watch.served();
        watch
    }

    /// Whether this host can shut a window it opens: the deadline thread runs and the door is
    /// bound. A door that could not be bound is tried again each time this is asked, so a name
    /// the previous host of the Instance was still giving up does not cost this one its windows.
    fn served(&self) -> bool {
        let mut door = locked(&self.door);
        if self.kept && door.is_none() {
            *door = door::Door::open(&self.named.0, &self.named.1, &self.shared);
        }
        door.is_some()
    }

    /// Stops watching and gives up both of the host's names, the door's first, so the next host
    /// of the Instance never finds this one's door still answering.
    pub(super) fn retire(self, socket: &Path, listener: &UnixListener) {
        drop(self);
        channel::unbind(socket, listener);
    }

    /// Runs one change of the rules the serve loop was asked for, in the watch's turn, and arms
    /// or clears the deadline by what the broker answered.
    ///
    /// An open is refused, with nothing asked of the broker, when this host could not shut the
    /// window afterwards. A change the broker did not confirm leaves a deny owed, which the
    /// watch pays without being asked again.
    pub(super) fn change(
        &self,
        request: EgressSetRequest,
        flip: impl FnOnce() -> Result<EgressSetOutcome, EgressSetFailure>,
    ) -> Result<EgressSetOutcome, EgressSetFailure> {
        let turn = locked(&self.shared.turn);
        self.flip(turn.is_some(), request, None, flip)
    }

    /// [`Self::change`] in a turn the caller holds, of a machine that is `windowed` or not, with an
    /// open that ends at `end` or, when that is not said, at the ceiling.
    fn flip(
        &self,
        windowed: bool,
        request: EgressSetRequest,
        end: Option<Instant>,
        flip: impl FnOnce() -> Result<EgressSetOutcome, EgressSetFailure>,
    ) -> Result<EgressSetOutcome, EgressSetFailure> {
        if request.open && windowed && !self.served() {
            return Err(EgressSetFailure::Unavailable);
        }
        let answer = flip();
        let mut state = locked(&self.shared.state);
        state.open = state.open.filter(|_| request.open);
        match answer {
            Ok(outcome) => {
                let end = end.unwrap_or_else(|| Instant::now() + self.ceiling);
                state.due = outcome.open.then_some(end);
                state.open = outcome.open.then_some((request, end));
                state.shut = false;
            }
            // Refused before the broker was asked: the rules are what they were.
            Err(EgressSetFailure::NotFound | EgressSetFailure::NotWindowed) => {}
            Err(_) if windowed => (state.due, state.open) = (Some(Instant::now()), None),
            Err(_) => {}
        }
        drop(state);
        self.shared.changed.notify_all();
        answer
    }

    /// Answers one egress request on the host's own socket.
    ///
    /// A request waits here behind every command before it, and its caller stops waiting long
    /// before a long command ends. An open nobody is waiting for is not performed: its caller
    /// has recorded the window as failed and shut, and opening it now would leave the egress
    /// open with nothing on record to close it. One whose answer cannot be delivered is shut
    /// again for the same reason.
    pub(super) fn answer(
        &self,
        stream: &mut UnixStream,
        request: EgressSetRequest,
        flip: impl FnOnce() -> Result<EgressSetOutcome, EgressSetFailure>,
    ) {
        let outcome = if request.open && door::hung_up(stream) {
            Err(EgressSetFailure::Unavailable)
        } else {
            self.change(request, flip)
        };
        let answer = match outcome {
            Ok(outcome) => Answer::EgressSet(outcome),
            Err(failure) => Answer::EgressRefused(failure),
        };
        let unheard = channel::answer(stream, &answer).is_err();
        if unheard && outcome.is_ok_and(|outcome| outcome.open) {
            let _owed = self.shared.deny(false);
        }
    }

    /// Makes the network `backend` reports follow a deny the watch made by itself.
    pub(super) fn settle(&self, backend: &mut KvmBackend, instance: &InstanceId) {
        if std::mem::take(&mut locked(&self.shared.state).shut) {
            backend.egress_was_denied(instance);
        }
    }

    #[cfg(test)]
    pub(super) fn due(&self) -> Option<Instant> {
        locked(&self.shared.state).due
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        locked(&self.shared.state).ended = true;
        self.shared.changed.notify_all();
    }
}
