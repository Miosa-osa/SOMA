//! The size a sandbox had before its suspension, and giving it back when it was not suspended.
//!
//! A capture holds no plugged memory, so a sandbox is first brought to its boot size. Its
//! automatic sizing rests while the suspension is at work ([`super::at_work::suspending`]), so
//! nothing grows it again meanwhile, and its range is never touched: it stays as its owner has it,
//! on disk too, whatever becomes of the suspension or of this process. What the sandbox had is on
//! disk as well until it has it back ([`crate::autosize::owed`]).

use soma::InstanceId;
use soma_local::{ResizeFailure, ResizeRequest, SuspensionFailure};

use super::at_work::Suspending;
use crate::autosize::owed;
use crate::facade::SandboxFacade;

/// What a suspension took from a sandbox before it asked for the capture.
pub(super) struct Lowered {
    /// The total the sandbox had, when that was more than it booted with.
    grown_mb: Option<u64>,
    /// The boot size, once it was asked for.
    lowered_to_mb: Option<u64>,
}

impl Lowered {
    /// Gives the sandbox's memory back down to its boot size.
    ///
    /// The guest gives back only what it is not using, and what it keeps makes the suspension
    /// refuse. The boot size is asked for also when nothing is plugged: the guest may still hold
    /// an offer it never took, which a suspension refuses too and only a resize withdraws.
    pub(super) fn before<F: SandboxFacade + ?Sized>(facade: &mut F, instance: &InstanceId) -> Self {
        let (mut grown_mb, mut lowered_to_mb) = (None, None);
        if let Ok(current) = facade.resize(instance, ResizeRequest::default())
            && current.memory.ceiling_mb > current.memory.booted_mb
        {
            // On disk before it is taken, for a service that is killed before it gives it back.
            // One still owed more has not got back what an earlier suspension took.
            if current.memory.plugged_mb > 0 {
                let still_owed = owed::size(instance).unwrap_or(0);
                owed::owe(instance, current.memory.total_mb.max(still_owed));
            }
            grown_mb = owed::size(instance);
            lowered_to_mb = Some(current.memory.booted_mb);
            let _ignored = facade.resize(instance, total(current.memory.booted_mb));
        }
        Self {
            grown_mb,
            lowered_to_mb,
        }
    }

    /// Gives back what was taken, unless `failure` says the sandbox has ended. A size its owner has
    /// asked for since stands instead: the host may have served it before the boot size, which
    /// then took it away again. One asked for while this one is given back is asked for once more.
    ///
    /// Every other failure may have left it running, and one that is gone answers a resize as
    /// not found. A machine that does not answer stays owed, and is asked again until it does.
    pub(super) fn give_back<F: SandboxFacade + ?Sized>(
        self,
        facade: &mut F,
        instance: &InstanceId,
        suspending: &Suspending,
        failure: &SuspensionFailure,
    ) {
        let Some(mut asked_mb) = self.lowered_to_mb else {
            return;
        };
        if failure.ended() {
            return;
        }
        let mut unanswered = None;
        while let Some(owed_mb) = suspending.owners_size().or(self.grown_mb)
            && owed_mb != asked_mb
        {
            asked_mb = owed_mb;
            let regrown = facade.resize(instance, total(owed_mb));
            unanswered = matches!(regrown, Err(ResizeFailure::Unavailable)).then_some(owed_mb);
            if !regrown.is_ok_and(|now| now.memory.total_mb == owed_mb) {
                eprintln!(
                    "soma-api: {} was not suspended and did not get its {owed_mb} MiB back",
                    instance.as_str()
                );
            }
        }
        match unanswered {
            Some(owed_mb) => owed::owe(instance, owed_mb),
            None => owed::settle(instance),
        }
    }
}

const fn total(memory_mb: u64) -> ResizeRequest {
    ResizeRequest {
        cpu_count: None,
        memory_mb: Some(memory_mb),
    }
}
