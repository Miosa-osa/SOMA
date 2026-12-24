//! Giving back the owner of an identity that names nothing on this host any more (ADR 0055).
//!
//! One rule decides, wherever it is asked: an identity that nobody holds, that has no sandbox
//! record and that no volume of its owner is bound to, is given back. A request that ends one of
//! the three applies it at once; the record sweep applies it to every recorded owner in turn, so
//! an identity a request could not decide on is not lost, also over a restart.

use std::{
    io,
    time::{Duration, Instant},
};

use soma::InstanceId;

use super::scope::release;
use crate::{
    facade::SandboxFacade,
    owners::{Access, Resource, releasing},
    volumes::{READ_LIMIT, VolumeFailure},
};

/// How long one sweep goes on looking at owners before it leaves the rest to the next.
///
/// The sweep holds a pooled facade meanwhile. The last read may outlast this by [`READ_LIMIT`].
const RECONCILE_LIMIT: Duration = Duration::from_secs(1);

/// Applies the rule to the recorded owners that follow `after`, and around to it again, until all
/// have been looked at, [`RECONCILE_LIMIT`] is over or the host daemon does not answer.
///
/// `after` is left at the last identity looked at, so one the daemon is slow about does not keep
/// the next sweep from the others.
pub(crate) fn reconcile<F: SandboxFacade + ?Sized>(facade: &mut F, after: &mut Option<InstanceId>) {
    let started = Instant::now();
    let Some(owners) = facade.owners() else {
        return;
    };
    let mut owned = match owners.identities(Resource::Sandbox) {
        Ok(owned) => owned,
        Err(error) => {
            eprintln!("soma-api: the record sweep could not list the sandbox owners: {error}");
            return;
        }
    };
    owned.sort_unstable();
    if let Some(after) = after.as_ref() {
        let seen = owned.partition_point(|identity| identity.as_str() <= after.as_str());
        owned.rotate_left(seen);
    }
    for identity in owned {
        if started.elapsed() >= RECONCILE_LIMIT {
            return;
        }
        let Ok(identity) = InstanceId::new(identity) else {
            continue;
        };
        let answered = give_back(facade, &identity);
        *after = Some(identity);
        if !answered {
            return;
        }
    }
}

/// Forgets the owner of `identity` when nothing needs it any more, and otherwise leaves it to the
/// next [`reconcile`].
///
/// A record keeps the owner whatever its phase: an ended sandbox still replays the operation that
/// ended it, and a launch that could not finish its cleanup is still the tenant's to destroy.
/// A caller lets go of its own hold on the identity ([`crate::owners::launching`]) first. A hold in
/// another service on this state root leaves the owner alone too.
///
/// Answers `false` when the host daemon did not answer, which costs the whole of [`READ_LIMIT`].
pub(super) fn give_back<F: SandboxFacade + ?Sized>(facade: &mut F, identity: &InstanceId) -> bool {
    if facade.owners().is_none() {
        return true;
    }
    // Asked before the identity is held as well, so that a sandbox that is there costs no lock.
    if !matches!(facade.has_record(identity), Ok(false)) {
        return true;
    }
    let _alone = match releasing(facade.owners(), identity) {
        Ok(Some(alone)) => alone,
        Ok(None) => return true,
        Err(error) => {
            eprintln!(
                "soma-api: the owner of {} could not be given back without its lock: {error}",
                identity.as_str()
            );
            return true;
        }
    };
    if !matches!(facade.has_record(identity), Ok(false)) {
        return true;
    }
    match facade.volume_owned(identity.as_str(), Some(READ_LIMIT)) {
        Ok(bound) => {
            let relied_on = bound.map(|bound| owned_together(facade, identity, &bound.volume));
            if matches!(relied_on, None | Some(Ok(false))) {
                release(facade, Resource::Sandbox, identity.as_str());
            }
            true
        }
        Err(failure) => failure != VolumeFailure::Transport,
    }
}

/// Whether the tenant that owns `identity` also owns `volume`, which is bound to it: another tenant
/// that took the identity would shut that one out of its own volume.
fn owned_together<F: SandboxFacade + ?Sized>(
    facade: &F,
    identity: &InstanceId,
    volume: &str,
) -> io::Result<bool> {
    let Some(owners) = facade.owners() else {
        return Ok(false);
    };
    let Some(owner) = owners.owner(Resource::Sandbox, identity.as_str())? else {
        return Ok(false);
    };
    Ok(owners.access(Resource::Volume, volume, &owner)? == Access::Owner)
}
