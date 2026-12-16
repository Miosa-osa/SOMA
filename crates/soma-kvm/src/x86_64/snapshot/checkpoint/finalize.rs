//! Post-resume checkpoint finalization: sync staged files, hash reflinked blocks concurrently,
//! and seal the `SOMACKP` v2 manifest while the guest is already live.

use std::{fs::File, thread};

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

/// Verifies staged files, computes `SOMACKP` v2 digests for any reflinked blocks concurrently,
/// builds the manifest, and writes `state.somackp` after the live guest has already resumed.
pub(super) fn finish_capture(
    captured: PausedCapture,
    request: &CheckpointRequest<'_>,
    hotplug: Option<crate::memory_layout::HotplugRegion>,
) -> Result<CheckpointManifest, SnapshotError> {
    let (overlay, volume) = finalize_artifacts(
        (request.targets.memory, captured.ram_bytes),
        (captured.overlay, request.targets.overlay),
        (captured.volume, request.targets.volume),
    )?;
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

/// Overlaps length verification of `memory.raw` with post-resume verification and sparse-block
/// hashing of `overlay` and `volume` using at most two bounded scoped threads
/// (`clone(CLONE_THREAD)` is allowlisted in steady-state seccomp). Falls back cleanly to inline
/// execution if thread creation hits the cgroup PID ceiling.
pub(super) fn finalize_artifacts(
    (memory_file, ram_bytes): (&File, u64),
    (overlay, overlay_file): (CapturedBlock, Option<&File>),
    (volume, volume_file): (CapturedBlock, Option<&File>),
) -> Result<(Digest, Digest), SnapshotError> {
    if matches!(overlay, CapturedBlock::Absent) && matches!(volume, CapturedBlock::Absent) {
        verify_staged_len(Artifact::Memory, memory_file, ram_bytes)?;
        return Ok((Digest::from_bytes([0; 32]), Digest::from_bytes([0; 32])));
    }
    thread::scope(|scope| {
        let mem_handle = thread::Builder::new()
            .name("soma-ckp-mem".to_owned())
            .spawn_scoped(scope, || {
                verify_staged_len(Artifact::Memory, memory_file, ram_bytes)
            })
            .ok();
        let ov_handle = if matches!(overlay, CapturedBlock::Absent) {
            None
        } else {
            thread::Builder::new()
                .name("soma-ckp-ovl".to_owned())
                .spawn_scoped(scope, || {
                    finalize_block(Artifact::Overlay, overlay, overlay_file)
                })
                .ok()
        };

        // Run the volume inline on the calling thread, plus any artifact whose thread could not
        // spawn (for example under a tight cgroup PID ceiling).
        let vol_res = finalize_block(Artifact::Volume, volume, volume_file);
        let ov_res = match ov_handle {
            Some(handle) => handle.join().unwrap_or(Err(SnapshotError::NotQuiescent(
                "overlay finalize panicked",
            ))),
            None => finalize_block(Artifact::Overlay, overlay, overlay_file),
        };
        let mem_res = match mem_handle {
            Some(handle) => handle
                .join()
                .unwrap_or(Err(SnapshotError::NotQuiescent("memory verify panicked"))),
            None => verify_staged_len(Artifact::Memory, memory_file, ram_bytes),
        };

        mem_res?;
        Ok((ov_res?, vol_res?))
    })
}

#[cfg(test)]
#[path = "finalize_tests.rs"]
mod tests;
