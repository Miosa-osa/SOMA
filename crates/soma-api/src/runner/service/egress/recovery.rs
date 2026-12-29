//! The denies a runner owes the sandboxes a restart left it, which it does not serve behind for long.
//!
//! After a restart the runner does not know which windows were open, and the timers died with it.
//! Asking every recovered sandbox to deny closes whatever was open. A host that is busy with a
//! command answers only when it has ended, or not until the control call gives up, so the asks are
//! not made one after the other in front of the public sockets: they run beside each other in the
//! places the sweep's closes take, and a start waits [`PATIENCE`] for all of them together. What
//! is left then is asked while the runner serves, by the same tasks, and nothing waits for it.

use std::{
    collections::VecDeque,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use soma::InstanceId;
use tokio::sync::watch;

use crate::runner::ids::SandboxId;

use super::{
    Runner,
    change::{Change, owe_deny},
    sweep::{Place, Sweep, Turn},
};

/// How long a recovery waits for the hosts of all the sandboxes it adopted, together.
const PATIENCE: Duration = Duration::from_secs(30);

/// One recovered sandbox whose host is still to be asked.
#[derive(Debug)]
struct Owed {
    id: SandboxId,
    instance: InstanceId,
    tenant: String,
}

/// The recovered sandboxes no host has been asked about yet, and how many asks have not ended.
#[derive(Debug, Default)]
pub(super) struct Recovery {
    owed: Mutex<VecDeque<Owed>>,
    unanswered: watch::Sender<usize>,
}

impl Sweep {
    /// Starts a deny for every recovered sandbox there is a place for, in order.
    ///
    /// The choice is made under the queue's lock. A place is freed before this is called for it,
    /// so whichever ask or close ends last finds every sandbox still owed.
    pub(super) fn ask_recovered(&self) {
        let closers = self.backend.window_closers();
        loop {
            let next = {
                let mut owed = self.owed();
                let mut placed: Option<(usize, Place)> = None;
                for (index, sandbox) in owed.iter().enumerate() {
                    if let Some(place) = self.closing.place(&sandbox.tenant, closers) {
                        placed = Some((index, place));
                        break;
                    }
                }
                placed.and_then(|(index, place)| Some((owed.remove(index)?, place)))
            };
            let Some((sandbox, place)) = next else {
                return;
            };
            tokio::spawn(self.clone().deny(sandbox, place));
        }
    }

    /// Asks one recovered sandbox's host to deny, holding its turn as any other change does:
    /// the runner may be serving meanwhile.
    async fn deny(self, sandbox: Owed, mut place: Place) {
        let Owed { id, instance, .. } = sandbox;
        let turn = self.turns.take(&id).await;
        let (windows, asked) = (Arc::clone(&self.windows), id.clone());
        let answered = self
            .backend
            .call(move |facade| {
                let _turn = turn;
                Change {
                    facade,
                    windows: &windows,
                    id: &asked,
                    instance: &instance,
                }
                .recover()
            })
            .await;
        if answered.is_err() {
            eprintln!("soma-api: runner could not ask the host of {id} to deny its egress");
            owe_deny(&self.windows, &id);
        }
        let settled = matches!(answered, Ok((true, _)));
        self.closing.ended(&id, settled);
        place.free();
        // Windows may have run out behind this ask, and they go before the next recovered sandbox.
        // A deny still owed waits for a later sweep, as one whose close failed does.
        self.run(if settled { Turn::Any } else { Turn::Untried });
        let ended = |left: &mut usize| *left = left.saturating_sub(1);
        self.closing.recovery.unanswered.send_modify(ended);
    }

    fn owed(&self) -> std::sync::MutexGuard<'_, VecDeque<Owed>> {
        let owed = &self.closing.recovery.owed;
        owed.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Runner {
    /// Asks the host of every sandbox in `recovered` to deny its egress, and returns once all
    /// have been asked or [`PATIENCE`] has passed.
    ///
    /// A sandbox that holds no window answers that there is nothing to change, which is ignored.
    /// The ones that answered are windowed, and are recorded as such. One that answered with its
    /// egress still open, or could not be asked, is logged and recorded as owed a deny, which the
    /// sweep then asks for until the host confirms it.
    ///
    /// Each was recorded as one that may be windowed when it was adopted, and only its host's
    /// own word changes that. Until its host has answered, an open asks the host instead of being
    /// refused.
    pub(in crate::runner::service) async fn close_recovered_windows(
        &self,
        recovered: &[SandboxId],
    ) {
        let owed: Vec<Owed> = recovered
            .iter()
            .filter_map(|id| {
                let owner = self.sandboxes.owner_of(id);
                Some(Owed {
                    id: id.clone(),
                    instance: id.instance_id()?,
                    tenant: owner.map(|owner| owner.tenant_id).unwrap_or_default(),
                })
            })
            .collect();
        let sweep = self.sweep();
        let unanswered = &self.egress_closing.recovery.unanswered;
        unanswered.send_modify(|left| *left += owed.len());
        sweep.owed().extend(owed);
        sweep.ask_recovered();
        let mut waiting = unanswered.subscribe();
        let all = tokio::time::timeout(PATIENCE, waiting.wait_for(|left| *left == 0)).await;
        if all.is_err() {
            eprintln!(
                "soma-api: runner is not waiting longer for {} recovered sandbox(es) to deny \
                 their egress; they are asked while it serves",
                *unanswered.borrow()
            );
        }
    }
}
