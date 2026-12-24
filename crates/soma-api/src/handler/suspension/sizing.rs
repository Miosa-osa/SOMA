//! The size a sandbox had before its suspension, and giving it back when it was not suspended.
//!
//! A capture holds no plugged memory, so a sandbox is first brought to its boot size, and its
//! automatic sizing stops so nothing grows it again meanwhile. A suspension that is then refused
//! leaves the sandbox running, so everything taken here is held in one value and given back
//! together.

use soma::InstanceId;
use soma_local::{ResizeRequest, SuspensionFailure};

use crate::autosize::{self, Policy};
use crate::facade::SandboxFacade;

/// What a suspension took from a sandbox before it asked for the capture.
pub(super) struct Lowered {
    policy: Option<Policy>,
    /// The total the sandbox had, when that was more than it booted with.
    grown_mb: Option<u64>,
}

impl Lowered {
    /// Stops the sandbox's automatic sizing and gives its memory back down to its boot size.
    ///
    /// The guest gives back only what it is not using, and what it keeps makes the suspension
    /// refuse. The boot size is asked for also when nothing is plugged: the guest may still hold
    /// an offer it never took, which a suspension refuses too and only a resize withdraws.
    pub(super) fn before<F: SandboxFacade + ?Sized>(facade: &mut F, instance: &InstanceId) -> Self {
        let policy = autosize::view(instance).policy;
        autosize::set(instance, None);
        let mut grown_mb = None;
        if let Ok(current) = facade.resize(instance, ResizeRequest::default())
            && current.memory.ceiling_mb > current.memory.booted_mb
        {
            grown_mb = (current.memory.plugged_mb > 0).then_some(current.memory.total_mb);
            let _ignored = facade.resize(instance, total(current.memory.booted_mb));
        }
        Self { policy, grown_mb }
    }

    /// Gives back what was taken, unless `failure` says the sandbox has ended.
    ///
    /// Every other failure may have left it running, and one that is gone answers a resize as
    /// not found and has its range dropped by the next reading.
    pub(super) fn give_back<F: SandboxFacade + ?Sized>(
        self,
        facade: &mut F,
        instance: &InstanceId,
        failure: &SuspensionFailure,
    ) {
        if matches!(failure, SuspensionFailure::Lost(_)) {
            return;
        }
        if let Some(grown_mb) = self.grown_mb {
            let regrown = facade.resize(instance, total(grown_mb));
            if !regrown.is_ok_and(|now| now.memory.total_mb == grown_mb) {
                eprintln!(
                    "soma-api: {} was not suspended and did not get its {grown_mb} MiB back",
                    instance.as_str()
                );
            }
        }
        if self.policy.is_some() {
            autosize::set(instance, self.policy);
        }
    }
}

const fn total(memory_mb: u64) -> ResizeRequest {
    ResizeRequest {
        cpu_count: None,
        memory_mb: Some(memory_mb),
    }
}
