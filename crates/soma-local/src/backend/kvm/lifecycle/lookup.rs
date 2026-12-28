//! Finding the Instance a request names, and saying honestly when this process never held it.
//!
//! These are the small decisions a caller cannot make for itself: whether an Instance is absent
//! because it never existed, because another process owns it, or because it has already been
//! released. Keeping them together, and apart from the lifecycle operations that use them, is
//! what stops a failure being reported as the wrong kind.

use soma::{
    BackendFailure, BackendFailureKind, CleanupDisposition, CleanupEvidence, CleanupMethod,
    CleanupReason, InstanceId,
};

use super::{KvmBackend, Live};
use crate::backend::kvm::{held::Held, host::Role, identity::LaunchIdentity};

impl KvmBackend {
    pub(in crate::backend::kvm) fn fail(
        &mut self,
        operation: &soma::OperationId,
        kind: BackendFailureKind,
    ) -> BackendFailure {
        BackendFailure::new(kind, self.clocks.elapsed_ns(operation))
    }

    /// Notes that the launch of `instance` that begins has made nothing yet.
    ///
    /// Only for a machine this process would hold itself: a hosted launch settles its own.
    pub(in crate::backend::kvm) fn begin_claim(&mut self, instance: &InstanceId) {
        self.unclaimed = matches!(self.role, Role::Resident).then(|| instance.clone());
    }

    /// Gives the Host Runtime, where one is configured, ownership of the Instance identity from
    /// before the machine exists, so a later process can address and end this Instance rather
    /// than finding nothing once this process is gone.
    ///
    /// From here on the rollback of the launch releases the Instance, unless the Host said that
    /// another launch has it.
    pub(in crate::backend::kvm) fn register(
        &mut self,
        operation: &soma::OperationId,
        instance: &InstanceId,
        identity: LaunchIdentity,
    ) -> Result<(), BackendFailure> {
        let registered = self.ownership.register(instance, identity);
        if registered != Err(BackendFailureKind::ResourceConflict) {
            self.unclaimed = None;
        }
        registered.map_err(|kind| self.fail(operation, kind))
    }

    /// Whether this is the rollback of a launch that ended before it claimed its Instance.
    /// Everything there is under the Instance then belongs to the machine that has it, the Host's
    /// record of it included.
    pub(super) fn rolls_back_nothing(
        &mut self,
        instance: &InstanceId,
        reason: CleanupReason,
    ) -> bool {
        self.unclaimed.take().as_ref() == Some(instance) && reason == CleanupReason::Rollback
    }

    /// What an operation naming an Instance this process is not driving reports.
    ///
    /// An Instance the Host Runtime still owns is a different fact from an unknown one. It
    /// exists and it is addressable, but its guest session is resident in the process that
    /// launched it, so no session here can serve it. That is a capability this Backend does not
    /// have yet rather than an absent Machine, and it stays missing until the machine runs in
    /// the worker the Host owns instead of inside the launching process.
    ///
    /// One this process does hold, and can no longer address, is unavailable whatever the Host says.
    pub(in crate::backend::kvm) fn absent_kind(&self, instance: &InstanceId) -> BackendFailureKind {
        if self.held_for(instance).is_none() && self.ownership.is_live(instance) {
            BackendFailureKind::Unsupported
        } else {
            BackendFailureKind::Unavailable
        }
    }

    /// The live sandbox for `instance`, if this Backend owns one that is still usable.
    ///
    /// A poisoned session is not live: what it answers next could belong to an earlier request.
    /// One this process held itself has been ended by then, while a jailed one whose worker gave no
    /// answer may still run until it is released ([`Self::worker_alive`]).
    pub(in crate::backend::kvm) fn live_for(&mut self, instance: &InstanceId) -> Option<&mut Live> {
        self.live
            .as_mut()
            .filter(|live| &live.instance == instance && live.held.is_usable())
    }

    /// The same, telling an Instance this process does not hold from one it holds and can no longer
    /// address. The second is still there to be destroyed, so it is never reported as absent.
    pub(in crate::backend::kvm) fn addressed<E>(
        &mut self,
        instance: &InstanceId,
        absent: E,
        unusable: E,
    ) -> Result<&mut Live, E> {
        match self.live.as_mut().filter(|live| &live.instance == instance) {
            None => Err(absent),
            Some(live) if !live.held.is_usable() => Err(unusable),
            Some(live) => Ok(live),
        }
    }

    /// What is held for `instance`, whether or not it still answers.
    fn held_for(&self, instance: &InstanceId) -> Option<&Held> {
        self.live
            .as_ref()
            .filter(|live| &live.instance == instance)
            .map(|live| &live.held)
    }

    /// The jailed worker process holding `instance`'s machine, when a worker holds it.
    pub(in crate::backend::kvm) fn worker_pid(&self, instance: &InstanceId) -> Option<i32> {
        self.held_for(instance).and_then(Held::worker_pid)
    }

    /// The cgroup leaf of the jail holding `instance`'s machine, whether or not the machine
    /// still answers, until that jail is proven gone.
    pub(in crate::backend::kvm) fn jail_leaf(&self, instance: &InstanceId) -> Option<String> {
        self.held_for(instance).and_then(Held::jail_leaf)
    }

    /// Whether the process holding `instance`'s machine still runs, also when it no longer answers.
    ///
    /// A jailed worker ends with its machine, also after an operation that failed and ended it, so
    /// one that runs may still hold a serving guest.
    pub(in crate::backend::kvm) fn worker_alive(&self, instance: &InstanceId) -> bool {
        self.held_for(instance).is_some_and(Held::worker_alive)
    }

    pub(in crate::backend::kvm) fn running_for(
        &mut self,
        instance: &InstanceId,
    ) -> Result<&mut Live, BackendFailureKind> {
        if self
            .live
            .as_ref()
            .is_none_or(|live| &live.instance != instance || !live.held.is_usable())
        {
            return Err(self.absent_kind(instance));
        }
        let live = self.live.as_mut().expect("checked live instance");
        if live.paused {
            return Err(BackendFailureKind::SandboxPaused);
        }
        Ok(live)
    }

    pub(in crate::backend::kvm) fn take_live(&mut self, instance: &InstanceId) -> Option<Live> {
        if self
            .live
            .as_ref()
            .is_some_and(|live| &live.instance == instance)
        {
            self.live.take()
        } else {
            None
        }
    }
}

/// The dispositions for an Instance this Backend never owned.
///
/// Every resource is `NotOwned` rather than `Complete`: this process holds no record that these
/// resources existed, so it cannot report having released them. A caller can still distinguish
/// this from a real release, which is the point.
pub(in crate::backend::kvm) fn not_owned_evidence() -> CleanupEvidence {
    CleanupEvidence::new(
        CleanupDisposition::NotOwned,
        CleanupDisposition::NotOwned,
        CleanupDisposition::NotOwned,
        CleanupDisposition::NotOwned,
        CleanupDisposition::NotOwned,
    )
    .with_method(CleanupMethod::NotApplicable)
}
