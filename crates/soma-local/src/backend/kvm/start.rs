//! How one Launch comes to hold a machine, either way it gets one.
//!
//! A Launch either claims a machine the pool prepared before the request arrived or restores one
//! of its own. Everything after that point is identical: the same registration with the Host
//! Runtime, the same fresh authority, the same mint, broker activation and link gate, and the
//! same withdrawal when the machine never reaches Ready. The arms differ only in where the
//! machine came from, which is exactly what the reported preparation class names.

use std::fs::File;

use soma::{BackendFailure, BackendFailureKind, InstanceId, OperationId, PreparationClass};
use soma_guest::SecretFile;
use soma_vmm::sandbox::{Network, Session, SessionError};

use super::held::Held;
use super::jailed::{Anchors, Jailed, Launching as JailedLaunching, NetworkLaunch};
use super::jailed_volume::open_resident;

use super::{
    KvmBackend,
    boot::boot_for,
    claim,
    identity::{LaunchIdentity, generation_bytes},
    lifecycle::LaunchTuning,
    network::Egress,
    prepared::PreparedGeneration,
};
mod build;

/// One sandbox that reached Ready, and how it came to exist.
pub(super) struct Started {
    /// Whether a prepared machine served this Launch or it built its own.
    pub(super) preparation: PreparationClass,
    /// Whichever process now holds the machine.
    pub(super) held: Held,
    /// When this Launch finished producing a machine, in nanoseconds since it was accepted.
    pub(super) launched: u64,
    /// The head ranges the guest read before Ready, for the pool to warm the next head with.
    pub(super) head_reads: Vec<soma_kvm::head_reads::HeadSpan>,
}

/// Everything a Launch needs to turn a claim or a restore into a running Instance.
///
/// The network and the secrets are owned rather than borrowed because they are transferred into
/// exactly one machine and must not be readable anywhere afterwards.
pub(super) struct Launching<'a> {
    pub(super) instance: &'a InstanceId,
    pub(super) prepared: &'a PreparedGeneration,
    pub(super) identity: LaunchIdentity,
    pub(super) vcpus: u16,
    pub(super) memory_mib: u64,
    pub(super) storage_mib: u64,
    pub(super) network: Network,
    pub(super) secrets: Vec<SecretFile>,
    /// This Instance's durable volume, absent when its Generation declares none.
    pub(super) volume: Option<soma::VolumeAttachment>,
    pub(super) checkpoint: Option<(&'a InstanceId, &'a OperationId)>,
    /// The decrypted Suspension this Instance resumes from, instead of the Generation's snapshot.
    pub(super) resume: Option<std::path::PathBuf>,
    /// Opt-in ephemeral writeback and transparent hugepage tuning.
    pub(super) tuning: LaunchTuning,
}

pub(in crate::backend::kvm) const fn failure_kind(error: SessionError) -> BackendFailureKind {
    match error {
        // The machine could not be built from artifacts the host presented as prepared, which
        // is a property of the host rather than of the request.
        SessionError::Create | SessionError::LaunchPage | SessionError::Network => {
            BackendFailureKind::Unavailable
        }
        // The guest exists but never reached, or lost, its authenticated session.
        SessionError::Boot
        | SessionError::Ready
        | SessionError::Secret
        | SessionError::Execute
        | SessionError::File
        | SessionError::Pty
        | SessionError::Workspace
        | SessionError::ExtraVolume
        | SessionError::Pause
        | SessionError::Resume
        | SessionError::Gone
        | SessionError::Poisoned
        | SessionError::Suspend => BackendFailureKind::GuestFailure,
        // Refused with nothing sent; the engine keeps the sandbox, as for any refusal before run.
        SessionError::GuestAgentOutdated => BackendFailureKind::GuestAgentOutdated,
        // Refused by the guest before it started a process, for which the sandbox is kept too.
        SessionError::CommandRefused => BackendFailureKind::WorkloadRejected,
        SessionError::GuestPaused => BackendFailureKind::SandboxPaused,
        // The guest runs on and the same pause may be asked for again.
        SessionError::PauseNotTaken => BackendFailureKind::MachineBusy,
        SessionError::CheckpointIncompatible => BackendFailureKind::CheckpointIncompatible,
    }
}

impl KvmBackend {
    /// Serves this Launch in a jail, from `claimed`, or from a machine built for it.
    pub(super) fn start(
        &mut self,
        operation: &OperationId,
        launching: Launching<'_>,
        egress: &mut Egress,
        claimed: Option<claim::ClaimedMachine>,
    ) -> Result<Started, BackendFailure> {
        if self.jail.is_some() {
            return self.launch_in_a_jail(operation, launching, egress);
        }
        // Before the machine, in a jail or not: only a volume that is locked stays the Instance's.
        let volume = open_resident(
            launching.instance,
            launching.volume.as_ref(),
            &launching.prepared.manifest.persistence,
        )
        .map_err(|kind| self.fail(operation, kind))?;
        match claimed {
            Some(claimed) => self.assign_claimed(operation, launching, egress, (claimed, volume)),
            None => self.restore_on_demand(operation, launching, egress, volume),
        }
    }

    /// Serves this Launch from a machine the pool prepared before the request arrived.
    ///
    /// The claimed machine is either assigned here or destroyed: `assign` consumes the claim,
    /// and a transfer that did not certainly complete never returns the machine to the pool.
    fn assign_claimed(
        &mut self,
        operation: &OperationId,
        launching: Launching<'_>,
        egress: &mut Egress,
        (claimed, volume): (claim::ClaimedMachine, Option<File>),
    ) -> Result<Started, BackendFailure> {
        let Launching {
            instance,
            prepared,
            identity,
            vcpus: _,
            memory_mib: _,
            storage_mib: _,
            network,
            secrets,
            volume: _,
            checkpoint: _,
            // Never set here: a resume claims nothing and is refused in a jail.
            resume: _,
            tuning,
        } = launching;
        self.register(operation, instance, identity)?;
        // The machine already exists, so this stamp separates the fresh authority this Launch
        // transferred from the session it then drives, exactly as the on-demand arm does.
        let launched = self.clocks.elapsed_ns(operation);
        match claimed.assign(
            prepared,
            identity,
            network,
            (secrets, tuning.ephemeral_writeback),
            volume,
            &mut |receipt| {
                egress
                    .activation(receipt)
                    .map_err(|()| SessionError::Network)
            },
        ) {
            Ok(session) => {
                // Read before the session is handed over: this is the only point at which the
                // launch's own view of the window is available.
                let head_reads = session.head_reads().to_vec();
                Ok(Started {
                    preparation: PreparationClass::PreparedWorker,
                    held: Held::Resident(session),
                    launched,
                    head_reads,
                })
            }
            Err(error) => Err(self.withdraw(operation, instance, error)),
        }
    }

    /// Serves this Launch by building the machine inside a jail this host holds nothing of.
    ///
    /// The Instance identity, the network claim, and the Host Runtime registration stay here,
    /// because they are the broker's work and none of them is something a jailed process can
    /// do. What crosses into the jail is a sealed descriptor table and nothing else.
    fn launch_in_a_jail(
        &mut self,
        operation: &OperationId,
        launching: Launching<'_>,
        egress: &mut Egress,
    ) -> Result<Started, BackendFailure> {
        let Some(anchors) = self.jail.take() else {
            return Err(self.fail(operation, BackendFailureKind::Unsupported));
        };
        let outcome = self.build_in_a_jail(operation, launching, egress, &anchors);
        self.jail = Some(anchors);
        outcome
    }

    /// Serves this Launch by building its own machine, because none was prepared for it.
    fn restore_on_demand(
        &mut self,
        operation: &OperationId,
        launching: Launching<'_>,
        egress: &mut Egress,
        volume: Option<File>,
    ) -> Result<Started, BackendFailure> {
        let Launching {
            instance,
            prepared,
            identity,
            vcpus: _,
            memory_mib,
            storage_mib: _,
            network,
            secrets,
            volume: _,
            checkpoint: _,
            resume,
            tuning,
        } = launching;
        let boot = boot_for(
            prepared,
            memory_mib,
            identity,
            (network, secrets),
            volume,
            (resume.as_deref(), tuning),
        )
        .map_err(|kind| self.fail(operation, kind))?;
        self.register(operation, instance, identity)?;
        let launched = self.clocks.elapsed_ns(operation);
        match Session::launch(boot, &mut |receipt| {
            egress
                .activation(receipt)
                .map_err(|()| SessionError::Network)
        }) {
            Ok(session) => Ok(Started {
                preparation: PreparationClass::OnDemand,
                held: Held::Resident(session),
                launched,
                // A machine that built its own disk built it where the guest can reach it already.
                head_reads: Vec::new(),
            }),
            Err(error) => Err(self.withdraw(operation, instance, error)),
        }
    }

    /// Ends the ownership of an Instance whose machine never reached Ready.
    ///
    /// A launch that ends here drops the lease, and dropping a lease releases it, so a guest
    /// that never reached its session leaves the broker holding nothing. The registration is
    /// withdrawn for the same reason: a Host owning an Instance no process serves is an
    /// Instance no client can ever end.
    fn withdraw(
        &mut self,
        operation: &OperationId,
        instance: &InstanceId,
        error: SessionError,
    ) -> BackendFailure {
        self.ownership.withdraw(instance);
        BackendFailure::new(failure_kind(error), self.clocks.elapsed_ns(operation))
    }
}

#[cfg(test)]
mod tests;
