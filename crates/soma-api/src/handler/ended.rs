//! The owner of an ended sandbox whose volume is still bound to its identity (ADR 0055).

use std::{
    collections::BTreeSet,
    sync::{Mutex, MutexGuard, PoisonError},
};

use soma::InstanceId;

use super::scope::{owns, release, unavailable};
use crate::{
    envelope::ApiError,
    facade::SandboxFacade,
    owners::{Resource, releasing},
    tenant::TenantId,
    volumes::{READ_LIMIT, VolumeFailure},
};

/// The identities whose volume was destroyed while nobody could tell whether its owner may go: the
/// identity was held, or the store or the daemon did not answer. The record sweep asks again.
///
/// It is this process's memory, so a restart leaves such an owner recorded.
static UNDECIDED: Mutex<BTreeSet<InstanceId>> = Mutex::new(BTreeSet::new());

fn undecided() -> MutexGuard<'static, BTreeSet<InstanceId>> {
    UNDECIDED.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whether the owner recorded for `identity` has to outlive the sandbox's record, because a volume
/// of that tenant is bound to the identity: another tenant that took it would shut the owner out of
/// its own volume. The volume's destroy gives the identity back.
///
/// `silent` says the host daemon did not answer an earlier read, and is set when it does not answer
/// this one: each costs its whole limit, so nothing is asked of it again.
///
/// # Errors
///
/// Returns a refusal when the owner or the volume could not be read.
pub(crate) fn outlives_its_record<F: SandboxFacade + ?Sized>(
    facade: &mut F,
    identity: &InstanceId,
    silent: &mut bool,
) -> Result<bool, ApiError> {
    let Some(tenant) = recorded_owner(facade, identity)? else {
        return Ok(false);
    };
    if *silent {
        return Err(VolumeFailure::Transport.refusal());
    }
    match facade.volume_owned(identity.as_str(), Some(READ_LIMIT)) {
        Ok(None) => Ok(false),
        Ok(Some(owned)) => owns(facade, Resource::Volume, &owned.volume, &tenant),
        Err(failure) => {
            *silent = failure == VolumeFailure::Transport;
            Err(failure.refusal())
        }
    }
}

/// Gives back the identity whose volume was just destroyed, when that volume was all that kept its
/// owner recorded. What cannot be decided now is left to [`settle`].
pub(super) fn release_after_volume<F: SandboxFacade + ?Sized>(facade: &mut F, identity: &str) {
    if let Ok(identity) = InstanceId::new(identity) {
        give_back(facade, identity, &mut false);
    }
}

/// Asks again about every identity left undecided, for as long as the host daemon answers.
pub(crate) fn settle<F: SandboxFacade + ?Sized>(facade: &mut F, silent: &mut bool) {
    let owed = undecided().clone();
    for identity in owed {
        if *silent {
            return;
        }
        undecided().remove(&identity);
        give_back(facade, identity, silent);
    }
}

fn give_back<F: SandboxFacade + ?Sized>(facade: &mut F, identity: InstanceId, silent: &mut bool) {
    let stays = releasing(&identity).and_then(|_alone| match facade.holds(&identity) {
        // The release of its record decides.
        Ok(true) => Some(true),
        Ok(false) => {
            let stays = outlives_its_record(facade, &identity, silent).ok()?;
            if !stays {
                release(facade, Resource::Sandbox, identity.as_str());
            }
            Some(stays)
        }
        Err(_) => None,
    });
    if stays.is_none() {
        undecided().insert(identity);
    }
}

fn recorded_owner<F: SandboxFacade + ?Sized>(
    facade: &F,
    identity: &InstanceId,
) -> Result<Option<TenantId>, ApiError> {
    let Some(owners) = facade.owners() else {
        return Ok(None);
    };
    owners
        .owner(Resource::Sandbox, identity.as_str())
        .map_err(|_| unavailable())?
        .map(|owner| crate::tenant::identify(Some(&owner)))
        .transpose()
}
