//! Leaving a machine host: the machine is released, and the record forgets what was proven gone.

use std::path::Path;

use soma::{BackendFailureKind, CleanupEvidence, InstanceId};
use soma_jail::LeafName;

use crate::backend::kvm::{
    KvmBackend,
    jailed::{self, Anchors},
    lifecycle::Force,
};

use super::{Kept, channel, kept, names, path, remember, unlinked, write};

/// Releases the machine as [`KvmBackend::cleanup_resident`] does, and forgets the jails its
/// record names only as each is proven gone.
///
/// Every way out of a machine host goes through this, so a host that leaves with a jail unproven
/// leaves the record that names it. That is the machine's own jail, and equally the jail of an
/// earlier launch in this host whose teardown was not proven: those are reclaimed here once the
/// machine is released, and the record goes on naming each that would not go.
///
/// # Errors
///
/// Returns what the release of the machine returned, and
/// [`BackendFailureKind::CleanupFailure`] when the machine was released and another jail the
/// record names, or one this process left, is not proven gone. Asking again tries those again.
pub(in crate::backend::kvm) fn release(
    backend: &mut KvmBackend,
    instance: &InstanceId,
    force: Force,
    socket: &Path,
) -> Result<CleanupEvidence, BackendFailureKind> {
    let own = backend.jail_leaf(instance);
    let evidence = backend.cleanup_resident(instance, force)?;
    if forgotten(socket, backend.jail.as_ref(), own.as_deref()) {
        Ok(evidence)
    } else {
        Err(BackendFailureKind::CleanupFailure)
    }
}

/// Reclaims every jail but `own`, which its release has just proven gone, among those the
/// record names and those this process left, and answers whether the record names none now.
///
/// The record beside a name is its host's. A host whose name was taken from it, as a process
/// built before the directory lock can do, may find another host's record there, and leaves it:
/// its own, if it is still there, names jails that whoever reads it next reclaims.
fn forgotten(socket: &Path, anchors: Option<&Anchors>, own: Option<&str>) -> bool {
    let left = jailed::take_left();
    let ours = || channel::standing(socket) == Some(true);
    let read = channel::alone_in_directory(socket, || ours().then(|| kept(&path(socket))));
    let (recorded, read) = match read {
        Ok(Some(Kept::Nothing)) => (Vec::new(), None),
        Ok(Some(Kept::Leaves(leaves, file))) => (names(&leaves), Some(file)),
        Ok(Some(Kept::Unreadable | Kept::Unseen)) | Err(()) => {
            remember(left);
            return false;
        }
        // Not this host's name any more, so not its record to change.
        Ok(None) => {
            remember(left);
            return true;
        }
    };
    let mut owed = Vec::new();
    for leaf in recorded.iter().chain(&left) {
        let gone = own == Some(leaf.as_str())
            || owed.contains(leaf)
            || LeafName::new(leaf)
                .is_ok_and(|leaf| anchors.is_some_and(|anchors| anchors.reclaimed(&leaf)));
        if !gone {
            owed.push(leaf.clone());
        }
    }
    if owed.is_empty() {
        // Only this host writes the record beside the name it holds, so the one read is the
        // one named, or a record of another host that took the name since and is left alone.
        return read.is_none_or(|read| {
            channel::alone_in_directory(socket, || !ours() || unlinked(socket, &read)) == Ok(true)
        });
    }
    if owed != recorded && write(socket, &owed, ours).is_err() {
        // What the record does not name is at least remembered while this process lasts.
        remember(
            owed.into_iter()
                .filter(|leaf| left.contains(leaf))
                .collect(),
        );
    }
    false
}
