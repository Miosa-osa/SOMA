//! Capturing a Generation in a jailed worker, on the side that still has a filesystem.
//!
//! The worker gets the kernel, the initramfs, the disks, and `/dev/kvm` as a machine gets its
//! descriptors, and with its one request the files it writes the snapshot into. It is not asked
//! what it wrote: whoever publishes the files measures them once the worker is gone.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::OwnedFd;
use std::time::{Duration, Instant};

use soma_jail::{
    ArtifactKind, ControlSocket, DescriptorManifest, DescriptorRole, JailSpec, LeafName, Phase,
    Resources, Rlimits,
};
use soma_vmm::Generation;
use soma_vmm::control::{Outcome, Request};
use soma_vmm::sandbox::{CAPTURE_DEADLINE, SourceDisks, SourceOutputs};

use super::build::{
    MACHINE_FD_BUDGET, MIB, VCPU_FD_BUDGET, WORKER_IDENTITY, cgroup_limits_for,
    extra_volume_fd_budget, pids_max_for_vcpus,
};
use super::control::Control;
use super::{ATTESTATION_CEILING, Anchors, RECONCILE_CEILING, fresh16, outcome};

/// How long a capture may take: the boot, and then writing and hashing the memory and the head.
const CAPTURE_CEILING: Duration = CAPTURE_DEADLINE.saturating_add(Duration::from_mins(18));
/// The files of the request, and the second handles the worker makes of the root and the head.
const CAPTURE_FDS: u32 = 6;
/// The least a capture may write into one file, for the state and the console of a small machine.
const SMALLEST_FILE_LIMIT: u64 = 64 * MIB;

/// Captures `generation` in a jailed worker, and returns once that worker is gone.
///
/// # Errors
///
/// Returns why the capture failed, or that the worker could not be proven gone, in which case the
/// files may still change and must not be used.
pub(in crate::backend::kvm) fn capture(
    generation: &Generation,
    disks: SourceDisks,
    outputs: &SourceOutputs,
) -> Result<(), String> {
    let anchors = Anchors::configured()
        .map_err(|kind| format!("the jail this host is configured with is unusable: {kind:?}"))?;
    let label = format!("soma-capture-{:032x}", u128::from_be_bytes(fresh16()));
    let spec = spec(generation, &label)?;
    let (control, worker) =
        ControlSocket::pair().map_err(|error| format!("the control socket: {error}"))?;
    let resources = resources(&anchors, &label, disks, worker)
        .map_err(|error| format!("open what the jail is given: {error}"))?;
    let handle = soma_jail::launch(&spec, &anchors.host, resources)
        .map_err(|error| format!("the jail was refused: {error}"))?;
    let pid = handle.pid();
    let captured = exchange(&Control::adopt(control), generation, outputs, |attested| {
        anchors.record(&label, &format!("jailed pid={pid} {attested}"));
        anchors.record_skipped_limits(&label, &handle.evidence().skipped_limits);
    });
    let (disposition, _evidence) = handle.reconcile(Instant::now() + RECONCILE_CEILING);
    if disposition.is_released() {
        captured
    } else {
        Err(format!("the jail {label} could not be proven gone"))
    }
}

/// Admits the worker, asks it for the capture, and waits for its one answer.
fn exchange(
    control: &Control,
    generation: &Generation,
    outputs: &SourceOutputs,
    attested: impl FnOnce(&str),
) -> Result<(), String> {
    let first = control
        .receive(ATTESTATION_CEILING)
        .map_err(|_| "the jailed worker never said where it runs".to_owned())?;
    attested(&first);
    outcome::admitted(&first).map_err(|(kind, unpaired)| {
        unpaired.map_or_else(
            || format!("the worker is not inside the jail: {kind:?}"),
            |unpaired| format!("not the worker of this release: {}", unpaired.reason()),
        )
    })?;
    let request = Request::Capture(generation.clone());
    match control.ask_with_files(&request, &outputs.descriptors(), CAPTURE_CEILING) {
        Ok(Outcome::Captured) => Ok(()),
        // The worker ran a hostile guest, so what it says goes to a terminal without any codes.
        Ok(Outcome::Rejected(reason)) => Err(reason
            .chars()
            .filter(|letter| !letter.is_control())
            .collect()),
        Ok(_) => Err("the jailed worker answered something else".to_owned()),
        Err(_) => Err("the jailed worker ended or did not answer".to_owned()),
    }
}

/// The descriptor roles of a capture, in manifest order.
fn roles(overlay: bool, volume: bool) -> Vec<DescriptorRole> {
    let mut roles = vec![
        DescriptorRole::Kvm,
        DescriptorRole::Artifact(ArtifactKind::Kernel),
        DescriptorRole::Artifact(ArtifactKind::Initramfs),
        DescriptorRole::RootDisk,
    ];
    if overlay {
        roles.push(DescriptorRole::OverlayHead);
    }
    if volume {
        roles.push(DescriptorRole::DataVolume);
    }
    roles.push(DescriptorRole::Control);
    roles
}

/// The jail of one capture: a sandbox's, for a machine of this Generation's full shape.
fn spec(generation: &Generation, label: &str) -> Result<JailSpec, String> {
    let (machine, devices) = (generation.machine(), generation.devices());
    let (vcpus, memory) = (machine.vcpus().get(), machine.memory().get());
    let volume = devices.volume_capacity().map(std::num::NonZeroU64::get);
    let manifest = DescriptorManifest::new(roles(devices.writable_disk(), volume.is_some()))
        .map_err(|error| error.to_string())?;
    let slots = u32::try_from(manifest.roles().len()).map_err(|error| error.to_string())?;
    let share = crate::backend::kvm::resize::burst::plan(vcpus, vcpus, soma::CpuTier::Shared);
    let pids_max = pids_max_for_vcpus(vcpus);
    Ok(JailSpec {
        identity: WORKER_IDENTITY,
        leaf: LeafName::new(label).map_err(|error| error.to_string())?,
        limits: cgroup_limits_for(memory.div_ceil(MIB), share, vcpus, None),
        rlimits: Rlimits {
            nofile: slots
                + CAPTURE_FDS
                + MACHINE_FD_BUDGET
                + extra_volume_fd_budget(devices.extra_volumes(), vcpus)
                + u32::from(vcpus) * VCPU_FD_BUDGET,
            nproc: pids_max,
            fsize_bytes: memory
                .max(machine.writable_disk().get())
                .max(volume.unwrap_or(0))
                .max(SMALLEST_FILE_LIMIT),
            address_space_bytes: None,
        },
        manifest,
        phase: Phase::Startup,
    })
}

fn resources(
    anchors: &Anchors,
    label: &str,
    disks: SourceDisks,
    control: OwnedFd,
) -> io::Result<Resources> {
    let kvm = OpenOptions::new().read(true).write(true).open("/dev/kvm")?;
    let log = OpenOptions::new()
        .create(true)
        .append(true)
        .open(anchors.log_for(label))?;
    let files = [
        Some(kvm),
        Some(disks.kernel),
        Some(disks.initramfs),
        Some(disks.root),
        disks.overlay,
        disks.volume,
    ];
    let roles = roles(files[4].is_some(), files[5].is_some());
    let descriptors = files
        .into_iter()
        .flatten()
        .map(OwnedFd::from)
        .chain([control]);
    Ok(Resources {
        null: File::open("/dev/null")?.into(),
        log: log.into(),
        executable: File::open(&anchors.worker)?.into(),
        descriptors: roles.into_iter().zip(descriptors).collect(),
    })
}

#[cfg(test)]
mod tests;
