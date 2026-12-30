//! Captures the state of a resident machine into broker-owned, unpublished files.

use std::{error::Error, fmt, fs::File, time::Duration};

use crate::{
    contract::MachineContract,
    snapshot::{
        Digest,
        device_state::DeviceState,
        manifest::{CandidateId, CheckpointManifest, CheckpointManifestError},
    },
    virtio::{MmioTransport, Slot},
    x86_64::{
        cpuid::GuestMachine,
        error::MachineError,
        sandbox::{
            SandboxMachine,
            pause::{PauseAttempt, PausedMachine},
        },
    },
};

use super::{Artifact, SnapshotError, device, profile, quiesce, vm_state::PausedVmState};

mod files;
mod finalize;
#[allow(unsafe_code)]
mod reflink;

use files::{capture_block, copy_image, validate_targets};
use finalize::{PausedCapture, finish_capture};

/// Unpublished, distinct private regular files created by the trusted broker.
pub struct CheckpointTargets<'a> {
    pub state: &'a File,
    pub memory: &'a File,
    pub overlay: Option<&'a File>,
    pub volume: Option<&'a File>,
}

/// The owning broker supplies the already-verified launch identity and pinned root digest.
pub struct CheckpointRequest<'a> {
    pub instance_id: [u8; 16],
    pub candidate_id: [u8; 32],
    pub root_digest: Digest,
    pub contract: MachineContract,
    pub grace: Duration,
    pub targets: CheckpointTargets<'a>,
}

#[derive(Debug)]
pub enum CheckpointError {
    Pause(MachineError),
    Capture(SnapshotError),
    Resume {
        capture: Option<SnapshotError>,
        resume: MachineError,
    },
}

impl fmt::Display for CheckpointError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Pause(error) => write!(formatter, "checkpoint did not confirm a pause: {error}"),
            Self::Capture(error) => write!(formatter, "{error}"),
            Self::Resume { resume, .. } => write!(
                formatter,
                "checkpoint could not resume the source: {resume}"
            ),
        }
    }
}

impl Error for CheckpointError {}

impl From<SnapshotError> for CheckpointError {
    fn from(error: SnapshotError) -> Self {
        Self::Capture(error)
    }
}

/// Pauses a running guest, captures its state into unpublished files, and resumes that guest.
///
/// Capture requires idle device queues and no plugged memory. What a guest that is writing left in
/// the queues of its disks is carried out first, while it is paused.
/// A mounted durable volume needs its own private target to preserve the same point in time.
/// The guest link is held down while state is captured and restored to its source setting before
/// the source resumes, including after a rejected capture.
/// If pausing times out before any state mutation, the source resumes cleanly and capture is
/// refused without poisoning the live machine.
/// `resumed` runs as soon as the source runs again, because hashing what was captured can take
/// minutes after that. It is not called when the source was never paused.
/// The host must discard the staging files on error and authenticate the result before publication.
///
/// # Errors
///
/// For invalid targets, pause timeout with clean resume, or unsupported live state, returns a
/// capture failure.
/// For a failure to confirm pause or resume after capture, returns a distinct failure.
pub fn capture_checkpoint(
    sandbox: &SandboxMachine,
    request: &CheckpointRequest<'_>,
    resumed: impl FnOnce(),
) -> Result<CheckpointManifest, CheckpointError> {
    validate_targets(&request.targets)?;
    CandidateId::new(request.candidate_id).map_err(SnapshotError::from)?;
    if request.instance_id == [0; 16] {
        return Err(SnapshotError::from(CheckpointManifestError::ZeroInstanceId).into());
    }
    if !sandbox.is_running() {
        return Err(SnapshotError::NotQuiescent("checkpoint requires a running sandbox").into());
    }
    match sandbox
        .try_pause_for_checkpoint(request.grace)
        .map_err(CheckpointError::Pause)?
    {
        PauseAttempt::Paused => {}
        PauseAttempt::TimedOutResumed => {
            return Err(
                SnapshotError::NotQuiescent("checkpoint pause timed out; source resumed").into(),
            );
        }
    }
    let link_was_up = sandbox.network_link_up();
    sandbox.set_network_link(false);
    let capture = sandbox
        .with_paused(|paused| capture_paused(paused, request))
        .unwrap_or(Err(SnapshotError::NotQuiescent(
            "checkpoint did not reach a complete pause",
        )));
    sandbox.set_network_link(link_was_up);
    if let Err(resume) = sandbox.resume() {
        return Err(CheckpointError::Resume {
            capture: capture.err(),
            resume,
        });
    }
    resumed();
    let captured = capture?;
    Ok(finish_capture(captured, request, sandbox.hotplug_region())?)
}

fn capture_paused(
    mut paused: PausedMachine<'_>,
    request: &CheckpointRequest<'_>,
) -> Result<PausedCapture, SnapshotError> {
    let bus = &mut *paused.bus;
    let has_mounted_volume = bus
        .volume()
        .is_some_and(|volume| !volume.device().is_placeholder());
    if bus.any_extra_volume_attached() {
        return Err(SnapshotError::VolumeNotPlaceholder);
    }
    if bus.volume().is_some() != has_mounted_volume
        || has_mounted_volume != request.targets.volume.is_some()
        || bus.overlay().is_some() != request.targets.overlay.is_some()
    {
        return Err(SnapshotError::NotQuiescent(
            "the checkpoint storage targets do not cover the guest devices",
        ));
    }
    // Only the disks are served here, below. For the other devices a retry may see idle queues, and
    // the resumed source keeps its pending notifications and interrupts even when this capture
    // refuses.
    if bus.net().is_some_and(|net| net.device().link_up()) {
        return Err(SnapshotError::NotQuiescent(
            "checkpoint requires the guest network link down",
        ));
    }
    if let Some(mem) = bus.mem().filter(|mem| !mem.device().is_quiescent()) {
        return Err(SnapshotError::MemoryPlugged {
            plugged_bytes: mem.device().plugged_size(),
        });
    }
    // An idle command session may exist in the source. None of its host-side transport state is
    // captured. A future restore must reset the guest channel before authenticating it again.
    quiesce::drain_blocks(bus, &paused.memory)?;
    quiesce::prove_guest_queues_idle(bus, &paused.memory)?;
    if !request.contract.accepts_memory(paused.ram_bytes) {
        return Err(SnapshotError::NotQuiescent(
            "checkpoint RAM exceeds the machine contract",
        ));
    }
    let machine = PausedVmState::read(
        paused.kvm,
        paused.vm,
        &paused.vcpus,
        paused.ram_bytes,
        |_| Ok(()),
    )?;
    let vcpus = u16::try_from(machine.vcpus.len())
        .map_err(|_| SnapshotError::NotQuiescent("checkpoint has too many vCPUs"))?;
    let (_, cpu_template) =
        profile::cpu_template(paused.kvm, GuestMachine::new(request.contract, vcpus))?;
    let overlay = capture_block(
        Artifact::Overlay,
        bus.overlay_mut().map(MmioTransport::device_mut),
        request.targets.overlay,
    )?;
    let volume = capture_block(
        Artifact::Volume,
        bus.volume_mut().map(MmioTransport::device_mut),
        request.targets.volume,
    )?;
    let devices = capture_devices(
        bus,
        request,
        overlay.pre_resume_digest(),
        volume.pre_resume_digest(),
    )?;
    let memory = copy_image(
        Artifact::Memory,
        request.targets.memory,
        paused.ram_bytes,
        |offset, bytes| {
            if paused.memory.read_image(offset, bytes) {
                Ok(())
            } else {
                Err(SnapshotError::NotQuiescent(
                    "guest RAM changed during checkpoint",
                ))
            }
        },
    )?;
    Ok(PausedCapture {
        machine,
        cpu_template,
        device_set: bus.device_set(),
        ram_bytes: paused.ram_bytes,
        memory,
        overlay,
        volume,
        devices,
    })
}

fn capture_devices(
    bus: &mut crate::virtio::MmioBus,
    request: &CheckpointRequest<'_>,
    overlay: Digest,
    volume: Digest,
) -> Result<Vec<(Slot, DeviceState)>, SnapshotError> {
    bus.snapshot_all()
        .into_iter()
        .map(|record| {
            let slot = record.slot;
            let digest = match slot {
                Slot::Root => request.root_digest,
                Slot::Volume => volume,
                slot if slot.is_extra_volume() => device::extra_volume_placeholder_digest(),
                _ => overlay,
            };
            let specific = device::specific(bus, slot, digest)
                .ok_or(SnapshotError::DeviceStateNotCanonical(slot))?;
            let state = device::canonical(slot, &record, specific, request.contract)?;
            if !device::reproduces(slot, &record, &state) {
                return Err(SnapshotError::DeviceStateNotCanonical(slot));
            }
            Ok((slot, state))
        })
        .collect()
}

#[cfg(test)]
mod tests;
