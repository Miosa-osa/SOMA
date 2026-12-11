//! Post-resume checkpoint finalization: sync staged files, hash reflinked blocks, and seal
//! the `SOMACKP` v2 manifest while the guest is already live.

use crate::{
    snapshot::{
        Digest,
        device_state::DeviceState,
        manifest::{CheckpointManifest, PageSize},
        memory::MemoryDescriptor,
    },
    virtio::{DeviceSet, Slot},
};

use super::{
    super::{
        Artifact, SnapshotError,
        capture::manifest::{Parts, build_parts},
        vm_state::PausedVmState,
    },
    CheckpointRequest,
    files::{CapturedBlock, finalize_block, seal_state, verify_staged_len, with_block_digest},
};

/// State captured during the paused window, finalized after `sandbox.resume()`.
pub(super) struct PausedCapture {
    pub(super) machine: PausedVmState,
    pub(super) cpu_template: Digest,
    pub(super) device_set: DeviceSet,
    pub(super) ram_bytes: u64,
    pub(super) memory: Digest,
    pub(super) overlay: CapturedBlock,
    pub(super) volume: CapturedBlock,
    pub(super) devices: Vec<(Slot, DeviceState)>,
}

/// Verifies staged files, computes `SOMACKP` v2 digests for any reflinked blocks, builds the
/// manifest, and writes `state.somackp` after the live guest has already resumed.
pub(super) fn finish_capture(
    captured: PausedCapture,
    request: &CheckpointRequest<'_>,
    hotplug: Option<crate::memory_layout::HotplugRegion>,
) -> Result<CheckpointManifest, SnapshotError> {
    verify_staged_len(Artifact::Memory, request.targets.memory, captured.ram_bytes)?;
    let overlay = finalize_block(Artifact::Overlay, captured.overlay, request.targets.overlay)?;
    let volume = finalize_block(Artifact::Volume, captured.volume, request.targets.volume)?;
    let mut devices = captured.devices;
    for (slot, state) in &mut devices {
        let updated = match *slot {
            Slot::Overlay if matches!(captured.overlay, CapturedBlock::Reflinked { .. }) => {
                Some(overlay)
            }
            Slot::Volume if matches!(captured.volume, CapturedBlock::Reflinked { .. }) => {
                Some(volume)
            }
            _ => None,
        };
        if let Some(digest) = updated {
            *state = with_block_digest(state, digest)?;
        }
    }
    let (header, sections) = build_parts(
        request.candidate_id,
        &captured.machine.vm,
        &captured.machine.vcpus,
        &Parts {
            contract: request.contract,
            cpu_template: captured.cpu_template,
            irqchip: &captured.machine.irqchip,
            routing: &captured.machine.routing,
            clock: &captured.machine.clock,
            pit: &captured.machine.pit,
            devices: &devices,
            device_set: captured.device_set,
            hotplug,
            memory: MemoryDescriptor::new(
                captured.memory,
                captured.ram_bytes,
                PageSize::FOUR_KIB.get(),
            )?,
        },
    )?;
    let manifest = CheckpointManifest::new_sparse(request.instance_id, header, sections)?;
    seal_state(request.targets.state, &manifest.encode())?;
    Ok(manifest)
}
