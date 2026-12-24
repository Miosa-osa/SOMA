//! The network of a machine that is gone, kept until the broker confirms that it took it back.
//!
//! The broker releases a bundle when it is asked to, and only the process that claimed it knows
//! which one to name. A process that forgot it after one unconfirmed release would answer the
//! next cleanup of the Instance with "nothing was held", which reads as a complete one.

use soma::{CleanupDisposition, InstanceId};

use crate::backend::kvm::{
    KvmBackend,
    network::{Egress, Released},
};

impl KvmBackend {
    /// Releases `egress` and whatever is still owed for `instance`, and keeps what the broker did
    /// not confirm.
    pub(super) fn give_back(
        &mut self,
        instance: &InstanceId,
        egress: &mut Egress,
    ) -> CleanupDisposition {
        // A machine its guest restarted holds another bundle than the one before it.
        let earlier = self.settle_network(instance);
        let now = match egress.release() {
            Released::Complete => CleanupDisposition::Complete,
            Released::NothingHeld => CleanupDisposition::NotOwned,
            // The broker was asked and could not confirm, so this process must not claim it did.
            Released::Incomplete => {
                let egress = std::mem::replace(egress, Egress::Declined);
                self.owed.push((instance.clone(), egress));
                CleanupDisposition::Incomplete
            }
        };
        match (earlier, now) {
            (CleanupDisposition::Incomplete, _) | (_, CleanupDisposition::NotOwned) => earlier,
            _ => now,
        }
    }

    /// Asks the broker again for every network `instance` still owes; `NotOwned` when it owes
    /// none.
    pub(in crate::backend::kvm) fn settle_network(
        &mut self,
        instance: &InstanceId,
    ) -> CleanupDisposition {
        let mut asked = CleanupDisposition::NotOwned;
        self.owed.retain_mut(|(of, egress)| {
            if of != instance {
                return true;
            }
            let kept = egress.release() == Released::Incomplete;
            if kept {
                asked = CleanupDisposition::Incomplete;
            } else if asked == CleanupDisposition::NotOwned {
                asked = CleanupDisposition::Complete;
            }
            kept
        });
        asked
    }

    /// Whether a machine this process released left a network the broker has not confirmed.
    pub(in crate::backend::kvm) const fn owes_network(&self) -> bool {
        !self.owed.is_empty()
    }
}
