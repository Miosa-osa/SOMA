//! The windows this runner closes on its own: the ones that ran out, and after a restart all of
//! them, because the timers that would have closed them died with the previous process.

use std::{sync::Arc, time::Instant};

use soma_local::EgressSetFailure;

use crate::runner::ids::SandboxId;

use super::{
    Runner,
    change::{CLOSED, Change, flip},
};

impl Runner {
    /// Closes every window that has run out. A close the host does not confirm is tried again on
    /// the next sweep; a sandbox that is gone has nothing left to close.
    ///
    /// A sandbox whose egress another call is changing right now is left to that call and to the
    /// next sweep: the sweep serves every sandbox, and does not wait on one.
    pub(in crate::runner::service) async fn close_expired_windows(&self) {
        for id in self.windows.expired(Instant::now()) {
            let Some(instance) = id.instance_id() else {
                self.windows.forget(&id);
                continue;
            };
            let Some(turn) = self.egress_turns.try_take(&id) else {
                continue;
            };
            let windows = Arc::clone(&self.windows);
            // The runner's own work, so it takes no tenant's place: one facade at a time.
            let _swept = self
                .backend
                .call(move |facade| {
                    let _turn = turn;
                    Change {
                        facade,
                        windows: &windows,
                        id: &id,
                        instance: &instance,
                    }
                    .expire();
                })
                .await;
        }
    }

    /// After a restart the runner does not know which windows were open, and the timers died with
    /// it. Asking every recovered sandbox to deny closes whatever was open; a sandbox that holds
    /// no window answers that there is nothing to change, which is ignored. The ones that
    /// answered are windowed, and are recorded as such. One that answered with its egress still
    /// open is windowed too, and is not shut: this pass records no window for it, so nothing
    /// here asks it again, and it is logged for the operator.
    pub(in crate::runner::service) async fn close_recovered_windows(
        &self,
        recovered: &[SandboxId],
    ) {
        for id in recovered {
            let Some(instance) = id.instance_id() else {
                continue;
            };
            let denied = self
                .backend
                .call(move |facade| flip(facade, &instance, CLOSED))
                .await;
            match denied {
                Ok((Ok(_), _)) => self.windows.created(id, "denied", true),
                Ok((Err(EgressSetFailure::FlipFailed), _)) => {
                    self.windows.created(id, "denied", true);
                    eprintln!("soma-api: runner could not confirm the egress of {id} denied");
                }
                Ok((Err(_), _)) | Err(_) => {}
            }
        }
    }

    /// Forgets the network record of every sandbox this runner no longer holds at all.
    ///
    /// The record is made at create, before the launch. A destroy and a failed waiting create
    /// forget it on their way out, but a launch that fails after an early answer leaves a
    /// tombstone that the reaper's sweep drops later, and a create abandoned before its launch
    /// drops its record outright; neither passes through anything that forgets. Run after the
    /// sweep, this keeps the window table no larger than the sandbox table. The two tables are
    /// read one after the other, never one inside the other's lock.
    pub(in crate::runner::service) fn forget_gone_windows(&self) {
        for id in self.windows.known() {
            if !self.sandboxes.holds(&id) {
                self.windows.forget(&id);
            }
        }
        self.egress_turns.prune();
    }
}
