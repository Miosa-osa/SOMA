//! The inputs a checkpoint restore hands its worker beyond the checkpoint's own descriptors: the
//! private head cloned for it and the broker's attestations of what need not be read again.

use std::fs::File;

use soma::BackendFailureKind;

use super::{Launching, build::Recovery};
use crate::backend::kvm::{
    boot::private_head_from, checkpoint::RestoreArtifacts, jailed_volume::VolumeOrigin,
};

pub(super) struct OpenedState {
    pub(super) memory: File,
    pub(super) state: File,
    pub(super) head: Option<File>,
    pub(super) recovery: Option<Recovery>,
}

pub(super) fn open_recovery(
    checkpoint: RestoreArtifacts,
    launching: &Launching<'_>,
    overlay: bool,
    volume: Option<(&File, &VolumeOrigin)>,
) -> Result<OpenedState, BackendFailureKind> {
    if checkpoint.overlay.is_some() != overlay {
        return Err(BackendFailureKind::WorkloadRejected);
    }
    let head = Recovery::clone_head(&checkpoint)?;
    let root = launching
        .prepared
        .attestation(&launching.prepared.manifest.root.descriptor);
    let private_head = crate::backend::kvm::boot::head_root_is_private();
    let private_scratch = crate::backend::kvm::scratch_volume::scratch_root_is_private();
    let attestations = Recovery::attestations(
        &checkpoint,
        head.as_ref(),
        volume,
        root,
        (private_head, private_scratch),
    );
    Ok(OpenedState {
        memory: checkpoint.memory,
        state: checkpoint.state,
        head,
        recovery: Some(Recovery {
            digest: checkpoint.digest,
            overlay: checkpoint.overlay,
            attestations,
        }),
    })
}

impl Recovery {
    /// A private head for this Instance cloned from the checkpoint's saved overlay.
    pub(super) fn clone_head(
        checkpoint: &RestoreArtifacts,
    ) -> Result<Option<File>, BackendFailureKind> {
        checkpoint
            .overlay
            .as_ref()
            .map(|template| {
                let template = template
                    .try_clone()
                    .map_err(|_| BackendFailureKind::Unavailable)?;
                private_head_from(template)
            })
            .transpose()
    }

    /// The broker's attestations of the checkpoint memory, the Generation root, the head cloned
    /// from the saved overlay, and a volume freshly materialized from an attested local checkpoint
    /// volume.
    ///
    /// Both the head and any checkpoint volume are vouched for only after materialization and
    /// locking, before any descriptor reaches the worker, and only while the saved checkpoint
    /// artifact still matches its local publication record. Cross-host imported checkpoints carry
    /// no publication record and are always hashed in full.
    pub(super) fn attestations(
        checkpoint: &RestoreArtifacts,
        head: Option<&File>,
        volume: Option<(&File, &VolumeOrigin)>,
        root: Option<soma_kvm::snapshot::ArtifactAttestation>,
        (private_head_root, private_scratch_root): (bool, bool),
    ) -> soma_kvm::snapshot::RestoreAttestations {
        let head = checkpoint
            .overlay
            .as_ref()
            .zip(head)
            .filter(|_| private_head_root)
            .and_then(|(saved, head)| {
                crate::backend::kvm::checkpoint::vouch_head(
                    saved,
                    checkpoint.overlay_attestation,
                    head,
                )
            });
        let volume =
            checkpoint
                .volume_file
                .as_ref()
                .zip(volume)
                .and_then(|(saved, (file, origin))| match origin {
                    VolumeOrigin::Scratch if private_scratch_root => {
                        crate::backend::kvm::checkpoint::vouch_volume(
                            saved,
                            checkpoint.volume_attestation,
                            file,
                        )
                    }
                    VolumeOrigin::Scratch => None,
                    VolumeOrigin::Staged(dir) => {
                        crate::backend::kvm::checkpoint::vouch_staged_volume(
                            saved,
                            checkpoint.volume_attestation,
                            dir,
                            file,
                        )
                    }
                });
        let memory = checkpoint.memory_attestation;
        soma_kvm::snapshot::RestoreAttestations {
            memory,
            root,
            head,
            volume,
        }
    }
}

#[cfg(test)]
mod tests;
