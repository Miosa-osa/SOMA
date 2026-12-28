//! One already-jailed, already-restored, identity-free worker parked before tenant claim.
//!
//! Security invariants:
//! - The worker runs inside its own full sterile jail (user/mnt/pid/net/ipc/uts namespaces, empty
//!   read-only root, cgroup v2 leaf under `SOMA_JAIL_CGROUP_ROOT`) and proves containment via
//!   [`ProbeReport`] before `Request::Prepare` is ever sent.
//! - While parked in the pool it holds zero tenant identity, zero secrets, zero writable overlay,
//!   zero volume, and zero network endpoint; vCPUs remain paused.
//! - [`PrimedJailed::claim`] consumes `self` by value: a successful claim transfers per-Instance
//!   descriptors via `SCM_RIGHTS`, unpauses and authenticates the guest, narrows seccomp via
//!   `Request::Seal`, and returns a live [`Jailed`]; any failure drops `self` and reconciles the
//!   jail immediately so nothing is leaked or reused.

use std::fs::File;

use soma::BackendFailureKind;
use soma_jail::{JailHandle, ProbeReport};
use soma_vmm::{
    Generation, InstanceId as VmmInstanceId, Launch, OperationId,
    control::{Outcome, Request},
};

use super::{
    ATTESTATION_CEILING, Anchors, Jailed, LAUNCH_CEILING, Launching, MIB, NetworkLaunch, control,
    outcome, primed_build,
};
use crate::backend::kvm::{
    boot::private_head_from, claim, identity::fresh16, prepared::PreparedGeneration,
};

/// One attested, identity-free jailed worker holding a paused sterile VM awaiting claim.
pub(in crate::backend::kvm) struct PrimedJailed {
    handle: Option<JailHandle>,
    control: Option<control::Control>,
    attestation: ProbeReport,
    generation: Generation,
    booted_vcpus: u16,
    leaf_label: String,
}

impl PrimedJailed {
    /// Launches a fresh sterile jail, verifies its [`ProbeReport`], and restores the read-only
    /// Generation with paused vCPUs.
    ///
    /// Any failure drops `self` and reconciles the jail (killing, reaping, and removing its
    /// cgroup v2 leaf and empty jail root).
    pub(in crate::backend::kvm) fn prepare(
        anchors: &Anchors,
        prepared: &PreparedGeneration,
        memory_mib: u64,
    ) -> Result<Self, BackendFailureKind> {
        if memory_mib.saturating_mul(MIB) != prepared.manifest.shape.memory_bytes {
            return Err(BackendFailureKind::WorkloadRejected);
        }
        let generation = primed_build::generation_spec(prepared, memory_mib)?;
        let leaf_label = format!("soma-prewarm-{:032x}", u128::from_be_bytes(fresh16()));
        let spec = primed_build::spec_primed(prepared, memory_mib, &leaf_label)?;
        let opened = primed_build::open_primed(anchors, prepared, &leaf_label)?;
        let handle =
            soma_jail::launch(&spec, &anchors.host, opened.resources).map_err(|error| {
                anchors.record(&leaf_label, &format!("primed jail launch refused: {error}"));
                BackendFailureKind::IsolationFailure
            })?;
        Self::admit_and_prepare(
            Some(handle),
            control::Control::adopt(opened.control),
            generation,
            prepared.manifest.shape.vcpu_count,
            leaf_label,
            Some(anchors),
        )
    }

    /// Reads and verifies the worker's [`ProbeReport`], then sends `Request::Prepare`.
    pub(super) fn admit_and_prepare(
        handle: Option<JailHandle>,
        control: control::Control,
        generation: Generation,
        booted_vcpus: u16,
        leaf_label: String,
        anchors: Option<&Anchors>,
    ) -> Result<Self, BackendFailureKind> {
        let mut primed = Self {
            handle,
            control: Some(control),
            attestation: outcome::UNATTESTED,
            generation,
            booted_vcpus,
            leaf_label,
        };
        let pid = primed.handle.as_ref().map_or(0, JailHandle::pid);
        let text = primed.control()?.receive(ATTESTATION_CEILING)?;
        if let Some(anchors) = anchors {
            anchors.record(
                &primed.leaf_label,
                &format!("jailed prewarm pid={pid} {text}"),
            );
            if let Some(handle) = &primed.handle {
                let skipped = &handle.evidence().skipped_limits;
                anchors.record_skipped_limits(&primed.leaf_label, skipped);
            }
        }
        primed.attestation = outcome::admitted(&text).map_err(|(kind, unpaired)| {
            if let (Some(anchors), Some(unpaired)) = (anchors, unpaired) {
                anchors.record(
                    &primed.leaf_label,
                    &format!(
                        "worker refused: not the worker this release installed ({})",
                        unpaired.reason()
                    ),
                );
            }
            kind
        })?;
        let reply = primed
            .control()?
            .ask(&Request::Prepare(primed.generation.clone()), LAUNCH_CEILING)
            .inspect_err(|error| {
                if let Some(anchors) = anchors {
                    anchors.record(
                        &primed.leaf_label,
                        &format!("jailed prewarm prepare failed: {error:?}"),
                    );
                }
            })?;
        outcome::prepared(&reply)?;
        Ok(primed)
    }

    /// Consumes this parked worker for `launching`, transfers per-Instance descriptors via
    /// `SCM_RIGHTS`, proves guest readiness, narrows seccomp to steady state, and returns the
    /// live [`Jailed`] machine.
    pub(in crate::backend::kvm) fn claim(
        self,
        anchors: &Anchors,
        launching: &Launching<'_>,
        network: Option<(File, NetworkLaunch<'_>)>,
    ) -> Result<Jailed, BackendFailureKind> {
        if launching.checkpoint.is_some() || launching.tuning.huge_pages {
            return Err(BackendFailureKind::Unsupported);
        }
        let devices = launching.prepared.manifest.device_set();
        if network.is_some() && !devices.net() {
            return Err(BackendFailureKind::WorkloadRejected);
        }
        let expected = primed_build::generation_spec(launching.prepared, launching.memory_mib)?;
        if expected != self.generation {
            return Err(BackendFailureKind::WorkloadRejected);
        }
        let (volume, _volume_bytes) = super::super::jailed_volume::open(launching, None)?;
        let overlay = if devices.overlay() {
            let (_, overlay_descriptor, _) =
                claim::snapshot(launching.prepared).ok_or(BackendFailureKind::Unavailable)?;
            let template = launching
                .prepared
                .open_artifact(&overlay_descriptor)
                .map_err(|_| BackendFailureKind::Unavailable)?;
            Some(private_head_from(template, launching.instance)?)
        } else {
            None
        };
        if needs_cpu_share_update(
            launching.vcpus,
            self.booted_vcpus,
            launching.tuning.cpu_tier,
        ) && let Some(handle) = self.handle.as_ref()
        {
            let share = launching
                .tuning
                .cpu_share(launching.vcpus, self.booted_vcpus);
            crate::backend::kvm::resize::apply_cpu_share(handle.cgroup(), share)
                .map_err(|_| BackendFailureKind::Unavailable)?;
        }
        let vmm_instance = VmmInstanceId::new(launching.instance_bytes)
            .map_err(|_| BackendFailureKind::WorkloadRejected)?;
        self.claim_with_descriptors(
            Some(anchors),
            launching.instance.as_str(),
            vmm_instance,
            launching.tuning.ephemeral_writeback,
            overlay,
            volume,
            network,
        )
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "per-Instance claim transfers exact identity, overlay, volume, and network authority together"
    )]
    pub(super) fn claim_with_descriptors(
        mut self,
        anchors: Option<&Anchors>,
        instance_label: &str,
        vmm_instance: VmmInstanceId,
        ephemeral_writeback: bool,
        overlay: Option<File>,
        volume: Option<File>,
        network: Option<(File, NetworkLaunch<'_>)>,
    ) -> Result<Jailed, BackendFailureKind> {
        let operation = OperationId::new(
            network
                .as_ref()
                .map_or_else(fresh16, |(_, net)| net.operation),
        )
        .map_err(|_| BackendFailureKind::WorkloadRejected)?;
        let launch = Launch::new(operation, vmm_instance, self.generation.clone())
            .with_ephemeral_writeback(ephemeral_writeback);
        let request = Request::Claim {
            launch,
            has_network: network.is_some(),
        };
        let reply = primed_build::exchange_claim(
            self.control()?,
            &request,
            overlay,
            volume,
            network,
            LAUNCH_CEILING,
        )
        .inspect_err(|error| {
            if let Some(anchors) = anchors {
                anchors.record(
                    instance_label,
                    &format!("jailed claim exchange failed: {error:?}"),
                );
            }
        })?;
        if let Outcome::Failure { detail, .. } = &reply
            && let Some(anchors) = anchors
        {
            anchors.record(
                instance_label,
                &format!("jailed worker refused claim: {detail}"),
            );
        }
        outcome::ready(&reply)?;
        if !matches!(reply, Outcome::Ready { operation_id } if operation_id == operation) {
            return Err(BackendFailureKind::GuestFailure);
        }
        self.control()?
            .ask(&Request::Seal, ATTESTATION_CEILING)
            .and_then(|reply| outcome::sealed(&reply))
            .inspect_err(|error| {
                if let Some(anchors) = anchors {
                    anchors.record(
                        instance_label,
                        &format!("jailed worker did not seal after claim: {error:?}"),
                    );
                }
            })?;
        let handle = self.handle.take();
        let control = self.control.take().ok_or(BackendFailureKind::Unavailable)?;
        Ok(Jailed::from_claimed(
            handle,
            control,
            vmm_instance,
            self.attestation.clone(),
        ))
    }

    fn control(&self) -> Result<&control::Control, BackendFailureKind> {
        self.control.as_ref().ok_or(BackendFailureKind::Unavailable)
    }
}

impl Drop for PrimedJailed {
    /// A dropped unclaimed or failed-claim worker is torn down: its process, its cgroup leaf and
    /// its empty jail root. A teardown that could not prove that keeps the leaf's name for the
    /// machine host's record.
    fn drop(&mut self) {
        if let Some(control) = self.control.take() {
            let _ignored = control.tell(&Request::Shutdown(0));
        }
        if let Some(handle) = self.handle.take() {
            super::release::reconcile_unasked(handle);
        }
    }
}

/// Whether claiming a prewarmed worker (prepared as full-shape `Shared`) must rewrite its cgroup
/// CPU limits for `launching_vcpus` and `cpu_tier`.
pub(in crate::backend::kvm) const fn needs_cpu_share_update(
    launching_vcpus: u16,
    booted_vcpus: u16,
    cpu_tier: soma::CpuTier,
) -> bool {
    launching_vcpus != booted_vcpus || !cpu_tier.is_shared()
}

mod parked;
#[cfg(test)]
mod tests;
