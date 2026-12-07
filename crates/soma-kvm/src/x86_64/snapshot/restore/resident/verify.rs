//! Disk, overlay head, and file-metadata verification for resident checkpoint restore.

use std::{fs::File, os::unix::fs::MetadataExt as _};

use super::super::{Sections, SnapshotError, attested};
use crate::{
    snapshot::{ArtifactAttestation, device_state::DeviceSpecific},
    virtio::Slot,
    x86_64::snapshot::Artifact,
};

pub(super) fn verify_head(
    head: Option<&mut File>,
    saved: Option<&mut File>,
    state: &Sections,
    attestation: Option<ArtifactAttestation>,
    sparse_blocks: bool,
) -> Result<(), SnapshotError> {
    match (head, saved, state.slot(Slot::Overlay)) {
        (None, None, None) => Ok(()),
        (Some(head), Some(saved), Some(_)) => {
            let current = metadata(Artifact::Overlay, head)?;
            let original = metadata(Artifact::Overlay, saved)?;
            if (current.dev(), current.ino()) == (original.dev(), original.ino()) {
                return Err(SnapshotError::NotQuiescent(
                    "the writable head aliases the saved overlay",
                ));
            }
            verify_disk(
                (Slot::Overlay, Artifact::Overlay, attestation),
                head,
                state,
                sparse_blocks,
            )
        }
        _ => Err(SnapshotError::DeviceStateNotCanonical(Slot::Overlay)),
    }
}

/// Checks one disk against its captured block record. The durable volume passes `None` and is
/// always hashed; the root and a freshly cloned head may carry the broker's attestation.
pub(super) fn verify_disk(
    (slot, artifact, attestation): (Slot, Artifact, Option<ArtifactAttestation>),
    file: &mut File,
    state: &Sections,
    sparse_blocks: bool,
) -> Result<(), SnapshotError> {
    let Some(DeviceSpecific::Block(block)) = state
        .slot(slot)
        .map(crate::snapshot::device_state::DeviceState::specific)
    else {
        return Err(SnapshotError::DeviceStateNotCanonical(slot));
    };
    let info = metadata(artifact, file)?;
    if block.capacity_sectors.checked_mul(512) != Some(info.len()) {
        return Err(SnapshotError::DeviceStateNotCanonical(slot));
    }
    let digest = attested::digest_with_mode(
        artifact,
        file,
        &info,
        attestation,
        block.image_digest,
        sparse_blocks,
    )?;
    if digest != block.image_digest {
        return Err(SnapshotError::StagingDigestMismatch(artifact));
    }
    Ok(())
}

pub(super) fn metadata(
    artifact: Artifact,
    file: &File,
) -> Result<std::fs::Metadata, SnapshotError> {
    let info = file
        .metadata()
        .map_err(|error| SnapshotError::io(artifact, "stat", &error))?;
    if !info.is_file() {
        return Err(SnapshotError::NotQuiescent(
            "checkpoint restore requires regular files",
        ));
    }
    Ok(info)
}
