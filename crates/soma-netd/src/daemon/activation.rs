//! An activate request: the one step that makes an assignment reachable.
//!
//! The assignment is held out of the live map for the kernel work, and the slot stays busy
//! until it is owned again or its teardown has finished, so a concurrent release waits for the
//! outcome instead of racing it.

use soma_guest::ActivationReceipt;

use crate::{Error, PeerIdentity, Reply, activate, error_code, release};

use super::{Slot, State, operation_of};

pub(super) fn activate_request(
    state: &State,
    peer: PeerIdentity,
    slot: Slot,
    receipt: &ActivationReceipt,
) -> Reply {
    let _busy = state.traffic.enter();
    let Some(mut owned) = state.disown(slot) else {
        return Reply::Failed(error_code(&Error::NotAssigned));
    };
    if owned.peer != peer.uid() {
        state.own(owned);
        return Reply::Failed(error_code(&Error::Unauthorized("assignment owner")));
    }
    if owned.assigned.activated_by(receipt) {
        state.own(owned);
        return Reply::Activated;
    }
    match activate(&mut owned.assigned, receipt) {
        Ok(_) => {
            state.own(owned);
            Reply::Activated
        }
        Err(error) => {
            let operation = operation_of(&owned.assigned);
            let record = owned.assigned.record().clone();
            let evidence = release(&state.broker, owned.assigned);
            if evidence.complete {
                state.forget(operation);
            }
            if evidence.recyclable {
                state.recycle(&record);
            }
            state.settle(slot);
            Reply::Failed(error_code(&error))
        }
    }
}
