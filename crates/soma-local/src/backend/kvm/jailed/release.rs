//! Releasing a jailed machine, and what is kept of one whose jail could not be proven gone.
//!
//! A release kills, reaps and removes the jail, and the handle that does it is spent by the
//! attempt. When the attempt cannot prove the jail gone, what names the jail is kept here, so the
//! next release of the same Instance tries the teardown again instead of finding nothing to
//! release and calling that a cleanup (SOMA#218). That lasts as long as the process holding the
//! handle does. A machine host also writes the leaf's name beside its socket, and whoever is asked
//! to release the Instance once the host is gone reclaims the jail from that name.

use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

use soma::{BackendFailureKind, CleanupMethod};
use soma_jail::{CgroupError, CgroupLeaf, JailLedger, LeafName, LedgerRecord};
use soma_vmm::control::Request;
use soma_vmm::{OperationId, Stop};

use super::super::{identity::fresh16, lifecycle::Force};
use super::{Anchors, Jailed, RECONCILE_CEILING, STOP_CEILING, outcome};

/// How long the kernel is given to let go of an empty leaf that is being removed.
const VACATE: Duration = Duration::from_millis(250);

/// A jail whose teardown was attempted and not proven.
pub(super) struct Unproven {
    /// How the machine ended, answered once the jail is proven gone.
    method: CleanupMethod,
    /// The cgroup root the jail's leaf is under, and the leaf and jail root it was built with.
    ///
    /// Absent only when the host's anchors were not at hand, in which case nothing can look
    /// again and every later release keeps failing.
    left: Option<(PathBuf, LedgerRecord)>,
}

impl Unproven {
    /// Kills whatever the leaf still holds, removes the leaf and the jail root, and answers
    /// whether nothing is left.
    ///
    /// The spent handle let go of its claim on the leaf when it was dropped, so this claims it
    /// as the recovery of a dead launcher's jail does. A leaf that has drained holds no process:
    /// the worker's memory, its descriptors and its volume lock went with it.
    fn settled(&self) -> bool {
        self.left.as_ref().is_some_and(|(cgroup_root, record)| {
            JailLedger::recover(cgroup_root, record, Instant::now() + RECONCILE_CEILING)
                .is_released()
        })
    }
}

/// The leaves of jails torn down where nobody was asking, and not proven gone: a launch that
/// failed, a prepared worker that was not claimed.
///
/// Such a teardown has no caller to answer, so what it left is kept for the one place that can
/// write it down, the machine host's record beside its socket. Few are kept: the record holds
/// few, and a process that leaves more has said so in its log.
pub(in super::super) struct Left(std::sync::Mutex<Vec<String>>);

/// What this process left.
static LEFT: Left = Left::new();
/// How many unproven leaves are remembered.
const MAX_LEFT: usize = 3;

impl Left {
    pub(in super::super) const fn new() -> Self {
        Self(std::sync::Mutex::new(Vec::new()))
    }

    /// Remembers `leaf` as the leaf of a jail whose teardown was not proven, unless it was.
    pub(in super::super) fn leave(&self, leaf: String, released: bool) {
        if released {
            return;
        }
        eprintln!("soma: the teardown of jail {leaf} was not proven");
        let mut left = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if left.len() < MAX_LEFT && !left.contains(&leaf) {
            left.push(leaf);
        }
    }

    /// Takes what [`Self::leave`] remembered, for whoever writes it down.
    pub(in super::super) fn take(&self) -> Vec<String> {
        std::mem::take(
            &mut *self
                .0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
    }
}

/// The name of the leaf a launch that claims no prepared worker builds for `instance`.
pub(in super::super) fn leaf_of(instance: &str) -> String {
    format!("soma-{instance}")
}

/// Tears down a jail nobody is asking about, and remembers its leaf unless it is proven gone.
pub(super) fn reconcile_unasked(handle: soma_jail::JailHandle) {
    let leaf = handle.ledger().record().leaf;
    let (disposition, _evidence) = handle.reconcile(Instant::now() + RECONCILE_CEILING);
    leave(leaf, disposition.is_released());
}

/// Remembers `leaf` as the leaf of a jail this process could not prove gone, unless it did.
pub(in super::super) fn leave(leaf: String, released: bool) {
    LEFT.leave(leaf, released);
}

/// Takes the leaves [`leave`] remembered, for whoever writes them down.
pub(in super::super) fn take_left() -> Vec<String> {
    LEFT.take()
}

impl Anchors {
    /// Kills whatever the jail built under `leaf` still holds, removes its leaf and its root, and
    /// answers whether nothing is left.
    ///
    /// For a jail whose supervisor is gone: all that is known of it is the leaf's name, which
    /// names its root too. A leaf whose supervisor still holds the lock on it is left alone and
    /// answers `false`. A supervisor built before that lock (ADR 0085) holds none, so its leaf
    /// is not told from an abandoned one and its worker is killed.
    pub(in super::super) fn reclaimed(&self, leaf: &LeafName) -> bool {
        let record = LedgerRecord {
            leaf: leaf.as_str().to_owned(),
            jail_root: self.host.jail_root_parent.join(leaf.as_str()),
            pid: None,
        };
        let deadline = Instant::now() + RECONCILE_CEILING;
        JailLedger::recover(&self.host.cgroup_root, &record, deadline).is_released()
    }

    /// Removes the leaf and the root of a jail under `leaf` that holds no process, and answers
    /// whether nothing is left. Nothing is killed and no ownership is asked for.
    ///
    /// For a leaf whose supervisor cannot be told from a dead one, where the caller is about to
    /// launch under the same name: a leaf that holds a process, or whose state cannot be read,
    /// answers `false` and is not touched, and an empty one can only be removed, which the
    /// kernel refuses for a leaf a process has entered since.
    pub(in super::super) fn vacated(&self, leaf: &LeafName) -> bool {
        let existing = match CgroupLeaf::open_existing(&self.host.cgroup_root, leaf.as_str()) {
            Ok(existing) => Some(existing),
            Err(CgroupError::Open(errno)) if errno == libc::ENOENT => None,
            Err(_) => return false,
        };
        if existing
            .as_ref()
            .is_some_and(|existing| !matches!(existing.populated(), Ok(false)))
        {
            return false;
        }
        let root = std::fs::remove_dir(self.host.jail_root_parent.join(leaf.as_str()));
        root.map_or_else(
            |error| error.kind() == std::io::ErrorKind::NotFound,
            |()| true,
        ) && existing.is_none_or(|existing| existing.remove(Instant::now() + VACATE).is_ok())
    }
}

impl Jailed {
    /// The cgroup leaf this machine's jail was built under, until the jail is proven gone.
    pub(in super::super) fn leaf(&self) -> Option<String> {
        self.handle
            .as_ref()
            .map(|handle| handle.ledger().record().leaf)
            .or_else(|| {
                let (_, record) = self.unproven.as_ref()?.left.as_ref()?;
                Some(record.leaf.clone())
            })
    }

    /// Releases the machine, and proves the jail is gone.
    ///
    /// A graceful stop asks the worker to stop its machine and waits for the receipt, for as long
    /// as `force` gives it; the jail of a worker that has not answered by then is killed. Either
    /// way the jail is reconciled afterwards, so the process, its cgroup leaf, and its empty
    /// root are removed rather than left for something else to find.
    ///
    /// # Errors
    ///
    /// Returns [`BackendFailureKind::CleanupFailure`] while the jail is not proven gone. The
    /// handle then answers no other request, and releasing it again tries the teardown again.
    pub(in super::super) fn release(
        &mut self,
        force: Force,
        anchors: Option<&Anchors>,
    ) -> Result<CleanupMethod, BackendFailureKind> {
        if let Some(unproven) = self.unproven.take() {
            if unproven.settled() {
                return Ok(unproven.method);
            }
            self.unproven = Some(unproven);
            return Err(BackendFailureKind::CleanupFailure);
        }
        let within = match force {
            Force::Immediately | Force::ToStartAgain => None,
            Force::OnlyIfTheGuestWillNotLeave => Some(STOP_CEILING),
            Force::AfterLastWrites(within) => Some(within),
        };
        let asked = within
            .filter(|_| !self.poisoned)
            .and_then(|within| self.ask_the_guest_to_leave(within));
        let Some(handle) = self.handle.take() else {
            return Ok(asked.unwrap_or(CleanupMethod::Forced));
        };
        let record = handle.ledger().record();
        let (disposition, _evidence) = handle.reconcile(Instant::now() + RECONCILE_CEILING);
        if disposition.is_released() {
            return Ok(asked.unwrap_or(CleanupMethod::Forced));
        }
        self.leave_unproven(
            asked,
            anchors.map(|anchors| (anchors.host.cgroup_root.clone(), record)),
        );
        Err(BackendFailureKind::CleanupFailure)
    }

    /// Records a teardown that was not proven, and stops the handle answering anything else.
    ///
    /// Whatever ends the jail later does it by force, so a guest that was asked to leave is kept
    /// as asked and then forced. The release that proves the jail gone may have been requested
    /// for another reason than this one, so `KvmBackend::release_for` names the method its
    /// caller is told.
    pub(super) fn leave_unproven(
        &mut self,
        asked: Option<CleanupMethod>,
        left: Option<(PathBuf, LedgerRecord)>,
    ) {
        self.poisoned = true;
        self.unproven = Some(Unproven {
            method: asked.map_or(CleanupMethod::Forced, |_| CleanupMethod::GracefulThenForced),
            left,
        });
    }

    fn ask_the_guest_to_leave(&mut self, within: Duration) -> Option<CleanupMethod> {
        let operation = OperationId::new(fresh16()).ok()?;
        let request = Request::Stop(Stop::new(operation, self.instance));
        let reply = self.control.ask(&request, within).ok()?;
        let acknowledged = outcome::stopped(&reply)?;
        // The worker leaves once its Machine proved cleanup, so nothing is left to shut down.
        let _ignored = self.control.tell(&Request::Shutdown(0));
        Some(if acknowledged {
            CleanupMethod::Graceful
        } else {
            CleanupMethod::GracefulThenForced
        })
    }
}

#[cfg(test)]
impl Jailed {
    /// A handle as [`Self::release`] leaves it when a first attempt could not prove its jail
    /// gone, over a socket whose far end a test plays. `asked` is what the guest answered.
    pub(in super::super) fn left_unproven_for_test(
        socket: soma_jail::ControlSocket,
        cgroup_root: &std::path::Path,
        record: LedgerRecord,
        asked: Option<CleanupMethod>,
    ) -> Self {
        let mut jailed = Self::for_test(socket);
        jailed.leave_unproven(asked, Some((cgroup_root.to_path_buf(), record)));
        jailed
    }
}
