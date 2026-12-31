//! Building the identity-free sterile jail for one prewarmed jailed worker.
//!
//! Only read-only Generation artifacts, `/dev/kvm`, and the pre-connected control socket enter
//! the jail at prewarm time. Zero writable overlay, zero durable volume, zero TAP, and zero
//! activation channel cross into the jail before a tenant claims the worker.

use std::{
    fs::{File, OpenOptions},
    num::NonZeroU64,
    os::fd::{AsFd as _, OwnedFd},
    time::{Duration, Instant},
};

use soma::BackendFailureKind;
use soma_jail::{
    ArtifactKind, ControlSocket, DescriptorManifest, DescriptorRole, JailSpec, LeafName, Phase,
    Resources, Rlimits,
};
use soma_vmm::{
    ContractVersion, DeclaredDevices, DiskBytes, Generation, GenerationId, HotplugBytes,
    MachineSpec, MemoryBytes, VcpuCount,
    control::{Outcome, Request},
    sandbox::ActivationChannel,
};

use super::NetworkLaunch;
use super::anchors::Anchors;
use super::build::{
    MACHINE_FD_BUDGET, MIB, VCPU_FD_BUDGET, WORKER_IDENTITY, cgroup_limits_for,
    extra_volume_fd_budget, pids_max_for_vcpus,
};
use super::control;
use crate::backend::kvm::{claim, identity::generation_bytes, prepared::PreparedGeneration};

/// Extra descriptor headroom reserved in `RLIMIT_NOFILE` for per-Instance claim FDs
/// (`OverlayHead`, `DataVolume`, `Tap`, `NetworkActivation`) delivered via `SCM_RIGHTS`.
pub(super) const CLAIM_EXTRA_FDS: u32 = 4;

/// The exact descriptor roles sealed into a prewarmed jail before claim.
///
/// Contains strictly read-only Generation artifacts, KVM, and Control: zero tenant writable
/// storage and zero network endpoints.
pub(super) const PRIMED_ROLES: [DescriptorRole; 5] = [
    DescriptorRole::Kvm,
    DescriptorRole::RootDisk,
    DescriptorRole::Artifact(ArtifactKind::MemorySnapshot),
    DescriptorRole::Artifact(ArtifactKind::DeviceState),
    DescriptorRole::Control,
];

/// Open read-only descriptors and control socket for one prewarmed sterile jail.
pub(super) struct OpenedPrimed {
    pub(super) resources: Resources,
    pub(super) control: ControlSocket,
}

/// Builds the [`JailSpec`] for one identity-free prewarmed worker.
pub(super) fn spec_primed(
    prepared: &PreparedGeneration,
    memory_mib: u64,
    leaf_label: &str,
) -> Result<JailSpec, BackendFailureKind> {
    let manifest_meta = &prepared.manifest;
    let booted_vcpus = manifest_meta.shape.vcpu_count;
    let manifest = DescriptorManifest::new(PRIMED_ROLES.to_vec())
        .map_err(|_| BackendFailureKind::WorkloadRejected)?;
    let slots =
        u32::try_from(manifest.roles().len()).map_err(|_| BackendFailureKind::WorkloadRejected)?;
    let share =
        crate::backend::kvm::resize::burst::plan(booted_vcpus, booted_vcpus, soma::CpuTier::Shared);
    let max_memory = memory_mib
        .saturating_mul(MIB)
        .saturating_add(crate::backend::kvm::hotplug::declared_bytes(prepared).unwrap_or(0));
    let storage = manifest_meta.template.writable_storage_bytes;
    let volume = if manifest_meta.persistence.enabled {
        u64::from(manifest_meta.persistence.size_class_gib) << 30
    } else {
        0
    };
    let extra_volumes = manifest_meta.device_set().extra_volumes();
    let data_volume_limit = if extra_volumes > 0 {
        soma_hostd::MAX_DATA_VOLUME_BYTES
    } else {
        0
    };
    let pids_max = pids_max_for_vcpus(booted_vcpus);
    Ok(JailSpec {
        identity: WORKER_IDENTITY,
        leaf: LeafName::new(leaf_label).map_err(|_| BackendFailureKind::WorkloadRejected)?,
        // Leave sterile primed workers unpinned while parked; single-CCD pinning applies on claim.
        limits: cgroup_limits_for(memory_mib, share, booted_vcpus, None),
        rlimits: Rlimits {
            nofile: slots
                + CLAIM_EXTRA_FDS
                + MACHINE_FD_BUDGET
                + extra_volume_fd_budget(extra_volumes, booted_vcpus)
                + u32::from(booted_vcpus.max(1)) * VCPU_FD_BUDGET,
            nproc: pids_max,
            fsize_bytes: max_memory
                .max(storage)
                .max(volume)
                .max(data_volume_limit)
                .max(MIB),
            address_space_bytes: None,
        },
        manifest,
        phase: Phase::Startup,
    })
}

/// Opens strictly read-only Generation artifacts, `/dev/kvm`, and the control socketpair for one
/// prewarmed sterile jail.
pub(super) fn open_primed(
    anchors: &Anchors,
    prepared: &PreparedGeneration,
    leaf_label: &str,
) -> Result<OpenedPrimed, BackendFailureKind> {
    fn unavailable<E>(_: E) -> BackendFailureKind {
        BackendFailureKind::Unavailable
    }
    let (memory_descriptor, _overlay_descriptor, state_descriptor) =
        claim::snapshot(prepared).ok_or(BackendFailureKind::Unavailable)?;
    let kvm = OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/kvm")
        .map_err(unavailable)?;
    let root = prepared
        .open_artifact(&prepared.manifest.root.descriptor)
        .map_err(unavailable)?;
    let memory = prepared
        .open_artifact(&memory_descriptor)
        .map_err(unavailable)?;
    let state = prepared
        .open_artifact(&state_descriptor)
        .map_err(unavailable)?;
    let (supervisor, worker) = ControlSocket::pair().map_err(unavailable)?;
    let descriptors = vec![
        (DescriptorRole::Kvm, OwnedFd::from(kvm)),
        (DescriptorRole::RootDisk, OwnedFd::from(root)),
        (
            DescriptorRole::Artifact(ArtifactKind::MemorySnapshot),
            OwnedFd::from(memory),
        ),
        (
            DescriptorRole::Artifact(ArtifactKind::DeviceState),
            OwnedFd::from(state),
        ),
        (DescriptorRole::Control, worker),
    ];
    Ok(OpenedPrimed {
        resources: Resources {
            null: OwnedFd::from(File::open("/dev/null").map_err(unavailable)?),
            log: OwnedFd::from(
                OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(anchors.log_for(leaf_label))
                    .map_err(unavailable)?,
            ),
            executable: OwnedFd::from(File::open(&anchors.worker).map_err(unavailable)?),
            descriptors,
        },
        control: supervisor,
    })
}

/// Builds the exact [`Generation`] description shared between `Request::Prepare` and
/// `Request::Claim` so both stages agree byte-for-byte.
pub(super) fn generation_spec(
    prepared: &PreparedGeneration,
    memory_mib: u64,
) -> Result<Generation, BackendFailureKind> {
    let devices = prepared.manifest.device_set();
    let (_, overlay_descriptor, _) =
        claim::snapshot(prepared).ok_or(BackendFailureKind::Unavailable)?;
    let disk_bytes = if devices.overlay() {
        overlay_descriptor.size
    } else {
        MIB
    };
    let mut machine = MachineSpec::new(
        VcpuCount::new(prepared.manifest.shape.vcpu_count)
            .map_err(|_| BackendFailureKind::WorkloadRejected)?,
        MemoryBytes::new(memory_mib.saturating_mul(MIB))
            .map_err(|_| BackendFailureKind::WorkloadRejected)?,
        DiskBytes::new(disk_bytes).map_err(|_| BackendFailureKind::WorkloadRejected)?,
    )
    .with_contract(
        ContractVersion::new(prepared.manifest.machine_contract.version)
            .map_err(|_| BackendFailureKind::WorkloadRejected)?,
    );
    if let Some(bytes) = crate::backend::kvm::hotplug::declared_bytes(prepared) {
        machine = machine.with_hotplug(
            HotplugBytes::new(bytes).map_err(|_| BackendFailureKind::WorkloadRejected)?,
        );
    }
    let mut declared = DeclaredDevices::new(devices.overlay(), devices.net())
        .with_extra_volumes(devices.extra_volumes());
    if prepared.manifest.persistence.enabled {
        let capacity =
            NonZeroU64::new(u64::from(prepared.manifest.persistence.size_class_gib) << 30)
                .ok_or(BackendFailureKind::WorkloadRejected)?;
        declared = declared.with_volume_capacity(capacity);
    }
    Ok(Generation::new(
        GenerationId::new(generation_bytes(&prepared.id)?)
            .map_err(|_| BackendFailureKind::WorkloadRejected)?,
        machine,
        declared,
    ))
}

/// Sends `Request::Claim` with its per-Instance `SCM_RIGHTS` descriptors, runs the network
/// activation handshake when attached, and reads the worker's `Ready` or `Failure` reply.
pub(super) fn exchange_claim(
    control: &control::Control,
    request: &Request,
    overlay: Option<File>,
    volume: Option<File>,
    network: Option<(File, NetworkLaunch<'_>)>,
    budget: Duration,
) -> Result<Outcome, BackendFailureKind> {
    let began = Instant::now();
    if let Some((tap, net_launch)) = network {
        let (broker, worker) =
            ControlSocket::pair().map_err(|_| BackendFailureKind::Unavailable)?;
        let channel = ActivationChannel::new(broker);
        channel
            .offer_with_vnet_hdr(net_launch.launch, &net_launch.pending, net_launch.vnet_hdr)
            .map_err(|_| BackendFailureKind::GuestFailure)?;
        {
            let mut fds = Vec::with_capacity(4);
            if let Some(head) = overlay.as_ref() {
                fds.push(head.as_fd());
            }
            if let Some(vol) = volume.as_ref() {
                fds.push(vol.as_fd());
            }
            fds.push(tap.as_fd());
            fds.push(worker.as_fd());
            control.tell_with_files(request, &fds)?;
        }
        // Drop local copies right away so worker exit produces prompt EOF.
        drop(worker);
        drop(tap);
        drop(overlay);
        drop(volume);
        channel
            .confirm(budget.saturating_sub(began.elapsed()), |receipt| {
                net_launch.egress.activate_sealed(receipt)
            })
            .map_err(|_| BackendFailureKind::GuestFailure)?;
        let text = control.receive(budget.saturating_sub(began.elapsed()))?;
        Outcome::decode(&text).map_err(|_| BackendFailureKind::Unavailable)
    } else {
        let mut fds = Vec::with_capacity(2);
        if let Some(head) = overlay.as_ref() {
            fds.push(head.as_fd());
        }
        if let Some(vol) = volume.as_ref() {
            fds.push(vol.as_fd());
        }
        if fds.is_empty() {
            control.tell(request)?;
        } else {
            control.tell_with_files(request, &fds)?;
        }
        drop(overlay);
        drop(volume);
        let text = control.receive(budget.saturating_sub(began.elapsed()))?;
        Outcome::decode(&text).map_err(|_| BackendFailureKind::Unavailable)
    }
}
