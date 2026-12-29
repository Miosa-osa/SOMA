//! The egress windows of the sandboxes the loopback listener created windowed (ADR 0096).
//!
//! A windowed sandbox starts with its egress denied and holds a broker bundle, so a caller can
//! open the public internet for one call and close it again. The guarantees are the runner's:
//!
//! - An open answers only after the host has put the rules in force.
//! - A failed open leaves the sandbox denied, and says so by closing again before it answers.
//! - A window is closed when it runs out, by this service, whether or not the caller returns.
//! - A close the host does not confirm stays recorded and due, so the sweep keeps trying.
//!
//! One call at a time changes a sandbox's egress and its record together: each holds the
//! sandbox's [`Turn`]. Without it a close answered before an open, and recorded after it, would
//! leave the host open with nothing on record to close it.
//!
//! The table is this process's memory. A restart loses it and the timers with it, so before
//! either listener accepts a request every sandbox on the host is recorded as owed a deny and
//! asked for it: a window that was open is closed, and a sandbox that holds none answers that it
//! has nothing to change. A sandbox that does not answer stays owed, and the sweep keeps asking.
//! A host whose backend can hold no window is not asked: nothing there is owed a deny.
//! Between the end of one process and the start of the next no window is closed at its own time.
//! The machine host closes it at the longest time a window may have
//! ([`soma_local::MAX_EGRESS_WINDOW`]); the host's broker holds no timer of its own.

use std::{
    collections::HashSet,
    sync::{Condvar, LazyLock, Mutex, PoisonError},
    time::{Duration, Instant},
};

use soma::{InstanceId, OperationId};
use soma_local::{EgressSetFailure, EgressSetOutcome, EgressSetRequest};

use crate::{
    facade::SandboxFacade,
    runner::windows::{Opening, Window, Windows},
};

mod sweep;

pub use sweep::Sweep;

/// How often the windows that ran out are closed.
pub const SWEEP_INTERVAL: Duration = Duration::from_secs(1);

/// Everything denied: what a close, an expiry and a failed open ask the host for.
pub const CLOSED: EgressSetRequest = EgressSetRequest {
    open: false,
    dns: false,
};

/// The window recorded for a deny this service still owes a sandbox: after a restart, or when a
/// close failed with no window on record. It is not a name a caller can give a window.
pub(crate) const OWED_DENY: &str = "(deny)";

static WINDOWS: LazyLock<Windows<InstanceId>> = LazyLock::new(Windows::default);
static TURNS: Turns = Turns {
    held: Mutex::new(None),
    freed: Condvar::new(),
};

/// The sandboxes whose egress is being changed right now.
struct Turns {
    held: Mutex<Option<HashSet<InstanceId>>>,
    freed: Condvar,
}

/// The right to change one sandbox's egress and its record, until dropped.
#[derive(Debug)]
pub struct Turn {
    instance_id: InstanceId,
}

/// Waits for the sandbox's turn.
#[must_use]
pub fn turn(instance_id: &InstanceId) -> Turn {
    let mut held = TURNS.held.lock().unwrap_or_else(PoisonError::into_inner);
    while !held
        .get_or_insert_with(HashSet::new)
        .insert(instance_id.clone())
    {
        held = TURNS
            .freed
            .wait(held)
            .unwrap_or_else(PoisonError::into_inner);
    }
    Turn {
        instance_id: instance_id.clone(),
    }
}

/// Takes the sandbox's turn when no other call holds it.
#[must_use]
pub fn try_turn(instance_id: &InstanceId) -> Option<Turn> {
    TURNS
        .held
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get_or_insert_with(HashSet::new)
        .insert(instance_id.clone())
        .then(|| Turn {
            instance_id: instance_id.clone(),
        })
}

impl Drop for Turn {
    fn drop(&mut self) {
        if let Some(held) = TURNS
            .held
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_mut()
        {
            held.remove(&self.instance_id);
        }
        TURNS.freed.notify_all();
    }
}

impl Turn {
    /// Asks the host to deny the sandbox's egress and records what it answered.
    ///
    /// A sandbox that holds no bundle has nothing open, and one that is gone has nothing at all,
    /// so both end the record. Any other failure leaves a window recorded and due now, whether
    /// or not one was on record: the caller must treat the egress as possibly open, and the
    /// sweep asks again. An answer that the egress is still open is such a failure, and is
    /// returned as [`EgressSetFailure::FlipFailed`]: an outcome returned here always says denied.
    ///
    /// # Errors
    ///
    /// Returns the host's own failure, or `FlipFailed` for a host that answered without denying.
    pub fn deny<F: SandboxFacade + ?Sized>(
        &self,
        facade: &mut F,
    ) -> Result<EgressSetOutcome, EgressSetFailure> {
        let instance_id = &self.instance_id;
        let answer = match facade.set_egress(instance_id, CLOSED) {
            // The host answered, and what it answered is that the rules still permit egress.
            Ok(outcome) if outcome.open => Err(EgressSetFailure::FlipFailed),
            answer => answer,
        };
        match answer {
            Ok(_) => {
                // Only a sandbox that holds a bundle confirms a deny, and only one created
                // denied and windowed holds one.
                if WINDOWS.base(instance_id).is_none() {
                    WINDOWS.created(instance_id, "denied", true);
                }
                WINDOWS.closed(instance_id);
            }
            Err(EgressSetFailure::NotWindowed) => WINDOWS.closed(instance_id),
            Err(EgressSetFailure::NotFound) => WINDOWS.forget(instance_id),
            Err(_) => {
                owe(instance_id);
                WINDOWS.expire_now(instance_id);
            }
        }
        answer
    }
}

/// Records that a sandbox with no window on record is owed a deny, and answers whether it did.
fn owe(instance_id: &InstanceId) -> bool {
    let owed = Window {
        id: OWED_DENY.to_owned(),
        dns: false,
        expires: Instant::now(),
        opening: false,
    };
    let fresh = matches!(WINDOWS.begin_open(instance_id, owed), Opening::Fresh);
    if fresh {
        // Due, and not an open in flight.
        WINDOWS.expire_now(instance_id);
    }
    fresh
}

/// Whether the record of a sandbox is a deny this service still owes it.
pub(crate) fn owed(instance_id: &InstanceId) -> bool {
    WINDOWS
        .current(instance_id)
        .is_some_and(|window| window.id == OWED_DENY)
}

/// The windows of this process's loopback listener.
pub(crate) fn windows() -> &'static Windows<InstanceId> {
    &WINDOWS
}

/// Records the network a create named, once its launch proved it.
pub fn created(instance_id: &InstanceId, egress: &'static str, windowed: bool) {
    WINDOWS.created(instance_id, egress, windowed);
}

/// Records what the create `launch` launched: see [`Windows::launched`].
pub(crate) fn launched(
    instance_id: &InstanceId,
    launch: &OperationId,
    network: Option<(&'static str, bool)>,
) {
    WINDOWS.launched(instance_id, launch, network);
}

/// Records what the restore `launch` launched: see [`Windows::restored`].
pub(crate) fn restored(instance_id: &InstanceId, launch: &OperationId) {
    WINDOWS.restored(instance_id, launch);
}

/// Forgets a sandbox whose machine is gone: its bundle, and any window on it, went with it.
pub fn forget(instance_id: &InstanceId) {
    WINDOWS.forget(instance_id);
}

/// Asks the host to deny a sandbox's egress, in the sandbox's turn. See [`Turn::deny`].
///
/// # Errors
///
/// Returns the host's own failure.
pub fn deny<F: SandboxFacade + ?Sized>(
    facade: &mut F,
    instance_id: &InstanceId,
) -> Result<EgressSetOutcome, EgressSetFailure> {
    turn(instance_id).deny(facade)
}

/// Closes one due window, and answers whether the host confirmed it. `None` is a sandbox whose
/// egress another call is changing: nothing was asked, and its window stays due.
fn close_due<F: SandboxFacade + ?Sized>(facade: &mut F, instance_id: &InstanceId) -> Option<bool> {
    let answer = try_turn(instance_id)?.deny(facade);
    Some(matches!(
        answer,
        Ok(_) | Err(EgressSetFailure::NotWindowed | EgressSetFailure::NotFound)
    ))
}

/// Records each of `instances` as owed a deny, as the first act after a restart. A sandbox this
/// process holds a window on is left alone: that window has a timer.
fn owe_all(instances: &[InstanceId]) {
    for instance_id in instances {
        let _fresh = owe(instance_id);
    }
}

/// Whether any window is due at this instant: a deny still owed, or a window that ran out.
fn any_due() -> bool {
    !WINDOWS.expired(Instant::now()).is_empty()
}
