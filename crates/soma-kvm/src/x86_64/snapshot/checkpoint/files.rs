//! Copy, reflink, and finalize checkpoint storage while retaining the broker's private handles.

use std::{
    collections::BTreeSet,
    fs::File,
    os::unix::fs::{FileExt as _, MetadataExt as _},
};

use crate::{
    snapshot::{
        Digest,
        device_state::{DeviceSpecific, DeviceState},
    },
    virtio::BlockDevice,
};

use super::{
    super::{Artifact, SnapshotError, sparse},
    CheckpointTargets,
    reflink::{self, ReflinkOutcome},
};

#[cfg(test)]
pub(super) const CHUNK: usize = 1 << 20;

/// Non-zero sentinel digest used only while validating device geometry before `sandbox.resume()`
/// finishes hashing a copy-on-write reflinked block artifact.
const PENDING_REFLINK_DIGEST: Digest = Digest::from_bytes([0xff; 32]);

/// Outcome of capturing one block artifact while the guest is paused.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum CapturedBlock {
    /// No block device or target for this slot.
    Absent,
    /// Bytes were copied during pause and `digest` was computed in that single pass.
    Hashed { digest: Digest, size: u64 },
    /// Bytes were reflinked copy-on-write during pause and will be hashed after `sandbox.resume()`.
    Reflinked { size: u64 },
}

impl CapturedBlock {
    /// Digest to place in the canonical device record during pre-resume validation.
    pub(super) const fn pre_resume_digest(self) -> Digest {
        match self {
            Self::Absent => Digest::from_bytes([0; 32]),
            Self::Hashed { digest, .. } => digest,
            Self::Reflinked { .. } => PENDING_REFLINK_DIGEST,
        }
    }
}

pub(super) fn validate_targets(targets: &CheckpointTargets<'_>) -> Result<(), SnapshotError> {
    let mut inodes = BTreeSet::new();
    for (artifact, file) in [
        (Artifact::State, Some(targets.state)),
        (Artifact::Memory, Some(targets.memory)),
        (Artifact::Overlay, targets.overlay),
        (Artifact::Volume, targets.volume),
    ] {
        let Some(file) = file else {
            continue;
        };
        let meta = file
            .metadata()
            .map_err(|error| SnapshotError::io(artifact, "inspect staging file", &error))?;
        if !meta.is_file()
            || meta.len() != 0
            || meta.mode() & 0o077 != 0
            || !inodes.insert((meta.dev(), meta.ino()))
        {
            return Err(SnapshotError::NotQuiescent(
                "checkpoint targets must be empty, private, and distinct regular files",
            ));
        }
    }
    Ok(())
}

pub(super) fn capture_block(
    artifact: Artifact,
    device: Option<&mut BlockDevice>,
    target: Option<&File>,
) -> Result<CapturedBlock, SnapshotError> {
    match (device, target) {
        (None, None) => Ok(CapturedBlock::Absent),
        (Some(device), Some(file)) => {
            device
                .flush_checkpoint()
                .map_err(|_| SnapshotError::NotQuiescent("could not flush the checkpoint disk"))?;
            let size = device.capacity_sectors() * 512;
            if let Some(backing) = device.checkpoint_backing_file() {
                if reflink::try_reflink(artifact, backing, file, size)? == ReflinkOutcome::Cloned {
                    return Ok(CapturedBlock::Reflinked { size });
                }
                let digest = sparse::copy_sparse_blocks_file(artifact, backing, file, size)?;
                return Ok(CapturedBlock::Hashed { digest, size });
            }
            let digest = copy_image(artifact, file, size, |offset, bytes| {
                match device.read_checkpoint(offset, bytes) {
                    Ok(n) if n == bytes.len() => Ok(()),
                    _ => Err(SnapshotError::NotQuiescent(
                        "could not read the checkpoint disk",
                    )),
                }
            })?;
            Ok(CapturedBlock::Hashed { digest, size })
        }
        _ => Err(SnapshotError::NotQuiescent(
            "checkpoint block device target mismatch",
        )),
    }
}

/// Verifies a captured block artifact after `sandbox.resume()` and produces its canonical
/// `SOMACKP` v2 sparse-block digest without blocking the HTTP response on `fsync`.
pub(super) fn finalize_block(
    artifact: Artifact,
    captured: CapturedBlock,
    target: Option<&File>,
) -> Result<Digest, SnapshotError> {
    match (captured, target) {
        (CapturedBlock::Absent, None) => Ok(Digest::from_bytes([0; 32])),
        (CapturedBlock::Hashed { digest, size }, Some(file)) => {
            verify_staged_len(artifact, file, size)?;
            Ok(digest)
        }
        (CapturedBlock::Reflinked { size }, Some(file)) => {
            verify_staged_len(artifact, file, size)?;
            sparse::hash_sparse_blocks_file(artifact, file, size)
        }
        _ => Err(SnapshotError::NotQuiescent(
            "checkpoint block device target mismatch",
        )),
    }
}

pub(super) fn copy_image(
    artifact: Artifact,
    file: &File,
    size: u64,
    read: impl FnMut(u64, &mut [u8]) -> Result<(), SnapshotError>,
) -> Result<Digest, SnapshotError> {
    sparse::copy_sparse_blocks_image(artifact, file, size, read)
}

/// Verifies the exact apparent length of a private staging file without blocking on `fsync`.
///
/// Durable `sync_all()` runs asynchronously after atomic publication on local capture, and
/// synchronously before any off-host export.
pub(super) fn verify_staged_len(
    artifact: Artifact,
    file: &File,
    expected_len: u64,
) -> Result<(), SnapshotError> {
    let length = file
        .metadata()
        .map_err(|error| SnapshotError::io(artifact, "size checkpoint staging file", &error))?
        .len();
    if length != expected_len {
        return Err(SnapshotError::StagingDigestMismatch(artifact));
    }
    Ok(())
}

/// Writes and verifies the bounded `state.somackp` manifest artifact.
pub(super) fn seal_state(file: &File, encoded: &[u8]) -> Result<(), SnapshotError> {
    file.write_all_at(encoded, 0).map_err(|error| {
        SnapshotError::io(Artifact::State, "write checkpoint staging file", &error)
    })?;
    let expected_len = u64::try_from(encoded.len()).unwrap_or(u64::MAX);
    verify_staged_len(Artifact::State, file, expected_len)?;
    let mut read_back = vec![0_u8; encoded.len()];
    file.read_exact_at(&mut read_back, 0).map_err(|error| {
        SnapshotError::io(Artifact::State, "rehash checkpoint staging file", &error)
    })?;
    if Digest::of(&read_back) != Digest::of(encoded) {
        return Err(SnapshotError::StagingDigestMismatch(Artifact::State));
    }
    Ok(())
}

/// Replaces the block image digest inside a validated canonical [`DeviceState`].
pub(super) fn with_block_digest(
    state: &DeviceState,
    digest: Digest,
) -> Result<DeviceState, SnapshotError> {
    let specific = match state.specific() {
        DeviceSpecific::Block(mut block) => {
            block.image_digest = digest;
            DeviceSpecific::Block(block)
        }
        other => other,
    };
    Ok(DeviceState::new(
        state.kind(),
        state.transport(),
        state.negotiated_features(),
        state.queues().to_vec(),
        specific,
    )?)
}
