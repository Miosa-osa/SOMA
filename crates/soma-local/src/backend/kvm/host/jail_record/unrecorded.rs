//! The jail of an Instance that no record names.

use std::path::Path;

use soma_jail::LeafName;

use crate::backend::kvm::jailed::{self, Anchors};

/// Who asks whether nothing is left of an Instance's jails, which decides what is done about a
/// leaf that no record names.
///
/// A leaf a record names was built by a host that locks its leaves, so a living supervisor's is
/// told from a dead one's: the first is left alone and the second is killed and removed, for
/// either asker. A leaf no record names may be that of a host built before both the record and
/// the lock, which looks unowned while its supervisor lives.
#[derive(Clone, Copy)]
pub(in crate::backend::kvm) enum Asked {
    /// A release of an Instance no host answers for. Whatever the unrecorded leaf holds is
    /// killed: the caller asked for the Instance to end, and the worker of a host built before
    /// the lock is ended with it, whether or not that host still runs.
    ToRelease,
    /// A host about to launch. Nothing is killed: an unrecorded leaf that holds a process, or
    /// that cannot be looked at, refuses the launch, and one that holds none is removed.
    ToLaunch,
}

/// Whether nothing is left of the jail of an Instance no record names.
///
/// A launch that claims no prepared worker names its leaf after the Instance, so that leaf is
/// looked for whether or not a host wrote it down, and a leaf that is not there answers at once.
/// A host that writes no record holds no lock on its leaf, so a leaf found here is not known to
/// be abandoned. For a release it is killed and removed all the same, which ends the worker of
/// such a host if the host still runs: where the live cgroup subtree is configured the host
/// process itself has left or been killed before this is asked ([`super::super::gone`]), and elsewhere
/// it may not have. For a launch nothing is killed ([`Anchors::vacated`]). A host that builds no
/// jails has none to look for.
pub(super) fn unrecorded(socket: &Path, anchors: Option<&Anchors>, asked: Asked) -> bool {
    let Some(anchors) = anchors else {
        return true;
    };
    let leaf = socket
        .file_stem()
        .and_then(|instance| instance.to_str())
        .and_then(|instance| LeafName::new(&jailed::leaf_of(instance)).ok());
    leaf.is_none_or(|leaf| match asked {
        Asked::ToRelease => anchors.reclaimed(&leaf),
        Asked::ToLaunch => anchors.vacated(&leaf),
    })
}
