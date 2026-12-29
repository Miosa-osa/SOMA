//! Reconcile work whose exact broker launch is still pending after its worker has stopped.
//!
//! A restore moves its volume through the durable steps below, each synced before the next.
//! "Revision" is the sidecar's last transition, which every hand-out of the disk replaces.
//!
//! 1. Staged: the directory with its intent and the replacement. The volume is untouched.
//! 2. Armed: `attached-revision`, chosen before anything is replaced.
//! 3. The preceding disk linked as `previous.img`.
//! 4. Published: the replacement renamed over the volume, whose sidecar is still the original.
//! 5. Attached: the sidecar at the armed revision. The broker answers its caller after this.
//! 6. Answered: `answered`, once the broker's record holds the restored machine. Nothing reverts
//!    the restore after this, and the next restore of the volume removes what it kept.
//!
//! A detach by a stop, a destroy or a detach by name can come after step 5. Of a restore that is
//! not answered it notes `detached-revision` and then writes the sidecar at that revision.
//!
//! A restore without the last note may be complete all the same: the note is one message, and a
//! lost one is not proof of anything. So the store never prunes such a restore, reverts it only
//! for a caller whose record says that nobody was answered, and refuses even that once the disk
//! may hold the writes of anything but this restore's own worker: a revision none of the steps
//! wrote.

use super::{
    DirectoryVolumes, IO_FAILURE, Intent, RETAINED, Staging, VolumeError, VolumeRecordKind,
    VolumeState, WorkspaceRestoreRequest, fs, inode, lock, open_regular, owned_volume,
    private_file, restore_path, rollback, stage_exists, superseded::HISTORY_PREFIX, sync,
};
use crate::{
    InstanceId, OperationId, VolumeId, VolumeSidecar,
    volume::{
        record::now_nanos,
        store::{index::Turn, reclaim, workspace::holds_stage},
    },
};
use std::{
    io::{ErrorKind, Read as _},
    path::Path,
};

const ACTIVATION: &str = "attached-revision";
const DETACHED: &str = "detached-revision";
/// The broker's record holds the machine this restore made, so its previous disk is superseded.
const ANSWERED: &str = "answered";

/// Puts one durable note in the directory of a restore, whole or not at all.
pub(super) fn record(
    store: &DirectoryVolumes,
    path: &Path,
    name: &str,
    bytes: &[u8],
) -> Result<(), VolumeError> {
    let pending = Staging::new(&store.root)?;
    pending.write(name, bytes)?;
    fs::rename(pending.path.join(name), path.join(name)).map_err(|_| IO_FAILURE)?;
    sync(path)
}

pub(super) fn arm(store: &DirectoryVolumes, path: &Path) -> Result<u64, VolumeError> {
    if let Some(revision) = noted(path, ACTIVATION)? {
        return Ok(revision);
    }
    let revision = now_nanos();
    record(store, path, ACTIVATION, &revision.to_be_bytes())?;
    Ok(revision)
}

fn noted(path: &Path, name: &str) -> Result<Option<u64>, VolumeError> {
    let marker = path.join(name);
    match fs::symlink_metadata(&marker) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Ok(meta) if meta.is_file() && meta.len() == 8 => {}
        _ => return Err(IO_FAILURE),
    }
    let mut bytes = [0; 8];
    private_file(&marker, false)?
        .read_exact(&mut bytes)
        .map_err(|_| IO_FAILURE)?;
    Ok(Some(u64::from_be_bytes(bytes)))
}

pub(super) fn answered(path: &Path) -> Result<bool, VolumeError> {
    path.join(ANSWERED).try_exists().map_err(|_| IO_FAILURE)
}

/// Whether there is a restore at `path` that a caller may still ask to revert.
///
/// Of an answered one nothing is left to revert. A start that reuses its operation is refused its
/// stage by the files still here, so it staged nothing of its own either.
fn unanswered(path: &Path) -> Result<bool, VolumeError> {
    Ok(stage_exists(path)? && !answered(path)?)
}

/// The step of this restore the volume is at.
#[derive(Clone, Copy, Eq, PartialEq)]
enum Step {
    /// The sidecar the restore was staged over.
    Original,
    /// The sidecar the restore's own publication wrote.
    Attached,
    /// The sidecar the detach of that publication wrote.
    Detached,
}

/// Which step of this restore wrote the volume's present revision, or `None` when another
/// operation did.
fn describes(
    path: &Path,
    intent: Intent,
    owner: &VolumeSidecar,
) -> Result<Option<Step>, VolumeError> {
    let revision = Some(owner.last_transition_nanos);
    Ok(match owner.state {
        VolumeState::Detached if revision == Some(intent.transition) => Some(Step::Original),
        VolumeState::Detached if revision == noted(path, DETACHED)? => Some(Step::Detached),
        VolumeState::Attached if revision == noted(path, ACTIVATION)? => Some(Step::Attached),
        _ => None,
    })
}

impl DirectoryVolumes {
    /// Reverts an interrupted restore after the broker confirms teardown under its restore lease.
    ///
    /// # Errors
    /// Refuses mismatched ownership, changed revisions, or a worker still using the disk.
    pub(in crate::volume::store) fn reconcile_workspace_restore(
        &self,
        request: &WorkspaceRestoreRequest,
    ) -> Result<(), VolumeError> {
        let fingerprint = self.restore_fingerprint(request)?;
        let mut state = self.turn(&[request.volume], &[request.checkpoint.source])?;
        state.settle_copies(request.checkpoint.source, request.operation);
        let owner = owned_volume(state.values(), request.checkpoint.source)?.clone();
        if owner.generation != request.checkpoint.generation || owner.volume != request.volume {
            return Err(VolumeError::ChangedIntent);
        }
        let path = restore_path(&self.directory(owner.volume), request.operation);
        if !unanswered(&path)? {
            return Ok(());
        }
        let intent = Intent::read(&path, fingerprint)?;
        self.revert(&mut state, owner, request.operation, intent)
    }

    /// As [`Self::reconcile_workspace_restore`], for a caller whose checkpoint is gone and who can
    /// name the restore by its Instance and operation only.
    ///
    /// The intent beside the replacement binds the files, and the revision binds the volume, so
    /// the reversal is held to the same evidence.
    ///
    /// The restore is looked for by its operation on every volume: one that has moved to another
    /// Instance since was handed out, so it is refused, not taken for a start that staged nothing.
    ///
    /// # Errors
    /// Refuses a root that is off its data mount, which shows no volume, unless this host's
    /// records say it has none, and otherwise as above.
    pub(in crate::volume::store) fn settle_workspace_restore(
        &self,
        instance: InstanceId,
        operation: OperationId,
    ) -> Result<(), VolumeError> {
        if !self.encrypted {
            // The records are kept off that mount, and every volume has one from before its
            // directory is made until it is destroyed. Without any, nothing was ever staged here.
            return if reclaim::none_recorded(&self.records) {
                Ok(())
            } else {
                Err(VolumeError::Encryption(
                    "the volume root is not on this host's encrypted data mount",
                ))
            };
        }
        let mut state = self.turn(&[], &[instance])?;
        state.settle_copies(instance, operation);
        let Some(volume) = self.restored_volume(operation, instance, &state)? else {
            return Ok(());
        };
        let owner = state
            .get(&volume)
            .filter(|owner| owner.instance == instance && owner.state != VolumeState::Deleting)
            .cloned()
            .ok_or(VolumeError::ChangedIntent)?;
        let path = restore_path(&self.directory(volume), operation);
        let intent = Intent::recorded(&path)?;
        self.revert(&mut state, owner, operation, intent)
    }

    /// The volume with an unanswered restore under `operation`, one of `instance` before any other.
    ///
    /// It reads the root and not the index, which leaves out a volume whose sidecar is unreadable.
    fn restored_volume(
        &self,
        operation: OperationId,
        instance: InstanceId,
        state: &Turn<'_>,
    ) -> Result<Option<VolumeId>, VolumeError> {
        let mut found = None;
        for entry in fs::read_dir(&self.root).map_err(|_| IO_FAILURE)? {
            let name = entry.map_err(|_| IO_FAILURE)?.file_name();
            let Some(volume) = name.to_str().and_then(|name| VolumeId::from_hex(name).ok()) else {
                continue;
            };
            if !unanswered(&restore_path(&self.directory(volume), operation))? {
                continue;
            }
            if state
                .get(&volume)
                .is_some_and(|owner| owner.instance == instance)
            {
                return Ok(Some(volume));
            }
            found = Some(volume);
        }
        Ok(found)
    }

    /// Notes that the broker's record holds the machine a published restore made.
    ///
    /// # Errors
    /// Refuses a restore that was never published, and an Instance that owns no volume any more:
    /// the restore then stays as it is, and its previous disk is kept.
    pub(in crate::volume::store) fn note_restore_answered(
        &self,
        instance: InstanceId,
        operation: OperationId,
    ) -> Result<(), VolumeError> {
        let state = self.turn(&[], &[instance])?;
        let owner = owned_volume(state.values(), instance)?;
        let path = restore_path(&self.directory(owner.volume), operation);
        if !unanswered(&path)? {
            return Ok(());
        }
        if holds_stage(&path)? {
            return Err(VolumeError::ChangedIntent);
        }
        record(self, &path, ANSWERED, b"")
    }

    /// Notes the revision a detach is about to write, when what it detaches is an unanswered
    /// restore exactly as its publication left it.
    ///
    /// The caller holds the disk's lock, so the restore's worker is gone and nothing else has had
    /// the disk. A crash before the sidecar follows leaves the attached revision, which the
    /// repeated detach finds again.
    pub(in crate::volume::store) fn note_restore_detached(
        &self,
        attached: &VolumeSidecar,
        revision: u64,
    ) -> Result<(), VolumeError> {
        for (_, path) in self.workspace_restores(attached.volume)? {
            if noted(&path, ACTIVATION)? == Some(attached.last_transition_nanos)
                && !answered(&path)?
            {
                record(self, &path, DETACHED, &revision.to_be_bytes())?;
            }
        }
        Ok(())
    }

    /// Discards what the restore staged, or puts the preceding disk back when it was published.
    pub(super) fn revert(
        &self,
        state: &mut Turn<'_>,
        mut owner: VolumeSidecar,
        operation: OperationId,
        intent: Intent,
    ) -> Result<(), VolumeError> {
        let directory = self.directory(owner.volume);
        let path = restore_path(&directory, operation);
        let backing = self.file(owner.volume);
        let step = describes(&path, intent, &owner)?;
        if holds_stage(&path)? {
            let original = open_regular(&backing, true)?;
            lock(&original)?;
            if step != Some(Step::Original) || inode(&original)? != intent.original {
                return Err(VolumeError::ChangedIntent);
            }
            return self.discard_staged_restore(&directory, &path, intent);
        }
        let revision = noted(&path, ACTIVATION)?.ok_or(VolumeError::ChangedIntent)?;
        let step = step.ok_or(VolumeError::ChangedIntent)?;
        if inode(&open_regular(&path.join(RETAINED), false)?)? != intent.original {
            return Err(VolumeError::ChangedIntent);
        }
        rollback(&directory, &path, &backing, intent)?;
        if step != Step::Original {
            owner.state = VolumeState::Detached;
            owner.last_transition_nanos = intent.transition;
            self.transition(VolumeRecordKind::DetachBegin, owner.volume)?;
            self.write_sidecar(&owner)?;
            self.transition(VolumeRecordKind::DetachEnd, owner.volume)?;
            state.insert(owner.volume, owner);
        }
        let history = directory.join(format!("{HISTORY_PREFIX}{}-{revision}", operation.hex()));
        if fs::symlink_metadata(&history).is_ok() {
            return Err(VolumeError::ChangedIntent);
        }
        fs::rename(&path, history).map_err(|_| IO_FAILURE)?;
        sync(&directory)
    }
}
