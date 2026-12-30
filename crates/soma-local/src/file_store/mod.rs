mod barrier;
mod document;
mod enumerate;
mod failure;
mod filesystem;
mod keeping;
mod kept;
mod layout;
mod lock;
mod revision;
mod turn;

use std::{
    fmt,
    path::{Path, PathBuf},
    sync::Arc,
};

use soma::{
    InstanceId, InstanceTurn, StateRecord, StateRevision, StateStore, StateStoreFailure,
    StoredState,
};

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub(crate) use self::kept::{Checkpoints, KeptRecords};
pub(crate) use self::layout::MACHINE_HOST_DIRECTORY;
pub use self::layout::SERVICE_DIRECTORY;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub(crate) use self::layout::{SUSPENSION_DIRECTORY, SUSPENSION_KEY_FILE};
use self::{
    barrier::{SyncBarrier, for_root},
    enumerate::instance_identities,
    failure::{capacity_exceeded, conflict, invalid_record, unavailable},
    filesystem::{ensure_directory, existing_directory},
    layout::{LOCK_DIRECTORY, shard_lock_path},
    lock::open_lock,
    revision::{first_revision, prune_superseded, read_document, remove_revisions, scan_revisions},
};
pub(crate) use lock::publication_lock;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub(crate) use lock::restore_lease;

/// A process-safe, revisioned local store rooted at an explicit caller-owned directory.
///
/// Every store opened on one root shares that root's sync barrier, because a
/// runner holds a pool of facades in one process and group commit only groups
/// if they share.
pub struct FileStateStore {
    root: PathBuf,
    locks: PathBuf,
    sync: Arc<SyncBarrier>,
    kept: Option<kept::KeptRecords>,
}

impl FileStateStore {
    /// Opens or creates an owner-private state root.
    ///
    /// # Errors
    ///
    /// Returns a typed storage failure when the root is empty, unsafe, or unavailable.
    pub fn open(root: impl Into<PathBuf>) -> Result<Self, StateStoreFailure> {
        let root = root.into();
        if root.as_os_str().is_empty() {
            return Err(invalid_record());
        }
        ensure_directory(&root)?;
        let locks = root.join(LOCK_DIRECTORY);
        ensure_directory(&locks)?;
        let sync = for_root(&root);
        Ok(Self {
            root,
            locks,
            sync,
            kept: None,
        })
    }

    fn with_instance_lock<T>(
        &self,
        instance_id: &InstanceId,
        operation: impl FnOnce(&Path) -> Result<T, StateStoreFailure>,
    ) -> Result<T, StateStoreFailure> {
        let directory = self.root.join(instance_id.as_str());
        let lock = open_lock(&shard_lock_path(&self.locks, instance_id))?;
        lock.lock().map_err(|_| unavailable())?;
        let result = operation(&directory);
        let unlocked = lock.unlock().map_err(|_| unavailable());
        match (result, unlocked) {
            (Ok(value), Ok(())) => Ok(value),
            (Err(error), _) | (Ok(_), Err(error)) => Err(error),
        }
    }
}

impl fmt::Debug for FileStateStore {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("FileStateStore")
    }
}

impl StateStore for FileStateStore {
    fn create(
        &mut self,
        instance_id: &InstanceId,
        record: StateRecord,
    ) -> Result<StateRevision, StateStoreFailure> {
        self.with_instance_lock(instance_id, |directory| {
            self.take_back(instance_id, directory)?;
            let write = self.sync.begin();
            ensure_directory(directory)?;
            if !scan_revisions(directory)?.is_empty() {
                return Err(conflict());
            }
            let first = first_revision();
            if let Err(failure) =
                self.publish(instance_id, directory, (first, &write), None, record)
            {
                // A create that wrote nothing leaves nothing: a directory with no record in it
                // would be listed as an Instance for good (SOMA#127).
                remove_empty_directory(directory);
                return Err(failure);
            }
            Ok(first)
        })
    }

    fn load(&mut self, instance_id: &InstanceId) -> Result<Option<StoredState>, StateStoreFailure> {
        self.with_instance_lock(instance_id, |directory| {
            self.take_back(instance_id, directory)?;
            if !existing_directory(directory)? {
                return Ok(None);
            }
            let revisions = scan_revisions(directory)?;
            let Some((revision, path)) = revisions.last_key_value() else {
                // An Instance directory with no revision is exactly an absent record: a create
                // writes its first revision under this same lock. The name is removed so the
                // listing stops naming it; one left by a create that failed before this store
                // cleaned up after itself goes the first time anything reads it.
                remove_empty_directory(directory);
                return Ok(None);
            };
            let record = read_document(path)?.record;
            Ok(Some(StoredState::new(*revision, record)))
        })
    }

    fn compare_exchange(
        &mut self,
        instance_id: &InstanceId,
        expected: StateRevision,
        replacement: StateRecord,
    ) -> Result<StateRevision, StateStoreFailure> {
        self.with_instance_lock(instance_id, |directory| {
            if !existing_directory(directory)? {
                return Err(conflict());
            }
            let revisions = scan_revisions(directory)?;
            let Some((current, current_path)) = revisions.last_key_value() else {
                return Err(conflict());
            };
            if *current != expected {
                return Err(conflict());
            }
            let previous = read_document(current_path)?;
            let next = next_revision(expected)?;
            let write = self.sync.begin();
            self.publish(
                instance_id,
                directory,
                (next, &write),
                Some(&previous),
                replacement,
            )?;
            prune_superseded(&revisions, next);
            Ok(next)
        })
    }

    fn release(
        &mut self,
        instance_id: &InstanceId,
        expected: StateRevision,
    ) -> Result<(), StateStoreFailure> {
        self.with_instance_lock(instance_id, |directory| {
            if !existing_directory(directory)? {
                return Err(conflict());
            }
            let revisions = scan_revisions(directory)?;
            let current = match revisions.last_key_value() {
                // The record is read once more so a release never removes a document this
                // store could not have returned, exactly as a replacement refuses one.
                Some((current, path)) if *current == expected => read_document(path)?,
                _ => return Err(conflict()),
            };
            // First, so a crash never leaves a copy that brings a released record back.
            self.forget(instance_id, Some(&current))?;
            remove_revisions(directory, &revisions, &self.sync.begin())?;
            remove_empty_directory(directory);
            Ok(())
        })
    }

    fn list(&mut self) -> Result<Vec<InstanceId>, StateStoreFailure> {
        instance_identities(&self.root)
    }

    fn turn(&self, instance_id: &InstanceId) -> Result<InstanceTurn, StateStoreFailure> {
        turn::take(&self.locks, instance_id)
    }

    fn turn_within(
        &self,
        instance_id: &InstanceId,
        wait: std::time::Duration,
    ) -> Result<Option<InstanceTurn>, StateStoreFailure> {
        turn::take_within(&self.locks, instance_id, wait)
    }
}

fn next_revision(current: StateRevision) -> Result<StateRevision, StateStoreFailure> {
    let next = current.get().checked_add(1).ok_or_else(capacity_exceeded)?;
    StateRevision::new(next).map_err(|_| capacity_exceeded())
}

/// Removes an Instance directory that holds nothing, and leaves one that holds anything.
///
/// Only an empty directory can be removed this way, so a revision or a file this store does not
/// know is never lost to it. A failure leaves the name for the next read to remove.
fn remove_empty_directory(directory: &Path) {
    let _ = std::fs::remove_dir(directory);
}

#[cfg(test)]
mod tests;
