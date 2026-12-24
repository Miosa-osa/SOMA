//! Releasing a jailed machine, and what is kept of one whose jail could not be proven gone.
//!
//! A release kills, reaps and removes the jail, and the handle that does it is spent by the
//! attempt. When the attempt cannot prove the jail gone, what names the jail is kept here, so the
//! next release of the same Instance tries the teardown again instead of finding nothing to
//! release and calling that a cleanup (SOMA#218). That lasts as long as the process holding the
//! handle does. A machine host also writes the leaf's name beside its socket, and whoever is asked
//! to release the Instance once the host is gone reclaims the jail from that name.

use std::{path::PathBuf, time::Instant};

use soma::{BackendFailureKind, CleanupMethod};
use soma_jail::{JailLedger, LeafName, LedgerRecord};
use soma_vmm::control::Request;
use soma_vmm::{OperationId, Stop};

use super::super::identity::fresh16;
use super::{Anchors, Jailed, RECONCILE_CEILING, STOP_CEILING, outcome};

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

impl Anchors {
    /// Kills whatever the jail built under `leaf` still holds, removes its leaf and its root, and
    /// answers whether nothing is left.
    ///
    /// For a jail whose supervisor is gone: all that is known of it is the leaf's name, which
    /// names its root too. A leaf a living supervisor still owns is left alone and answers
    /// `false`.
    pub(in super::super) fn reclaimed(&self, leaf: &LeafName) -> bool {
        let record = LedgerRecord {
            leaf: leaf.as_str().to_owned(),
            jail_root: self.host.jail_root_parent.join(leaf.as_str()),
            pid: None,
        };
        let deadline = Instant::now() + RECONCILE_CEILING;
        JailLedger::recover(&self.host.cgroup_root, &record, deadline).is_released()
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
    /// A graceful stop asks the worker to stop its machine and waits for the receipt. Either
    /// way the jail is reconciled afterwards, so the process, its cgroup leaf, and its empty
    /// root are removed rather than left for something else to find.
    ///
    /// # Errors
    ///
    /// Returns [`BackendFailureKind::CleanupFailure`] while the jail is not proven gone. The
    /// handle then answers no other request, and releasing it again tries the teardown again.
    pub(in super::super) fn release(
        &mut self,
        forced: bool,
        anchors: Option<&Anchors>,
    ) -> Result<CleanupMethod, BackendFailureKind> {
        if let Some(unproven) = self.unproven.take() {
            if unproven.settled() {
                return Ok(unproven.method);
            }
            self.unproven = Some(unproven);
            return Err(BackendFailureKind::CleanupFailure);
        }
        let asked = if forced || self.poisoned {
            None
        } else {
            self.ask_the_guest_to_leave()
        };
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
    /// Whatever ends the jail later does it by force, so a guest that left when asked is
    /// reported as asked and then forced, never as a forced end nobody asked before.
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

    fn ask_the_guest_to_leave(&mut self) -> Option<CleanupMethod> {
        let operation = OperationId::new(fresh16()).ok()?;
        let request = Request::Stop(Stop::new(operation, self.instance));
        let reply = self.control.ask(&request, STOP_CEILING).ok()?;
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
    /// gone, over a socket whose far end a test plays.
    pub(in super::super) fn left_unproven_for_test(
        socket: soma_jail::ControlSocket,
        cgroup_root: &std::path::Path,
        record: LedgerRecord,
    ) -> Self {
        let mut jailed = Self::for_test(socket);
        jailed.leave_unproven(None, Some((cgroup_root.to_path_buf(), record)));
        jailed
    }
}
