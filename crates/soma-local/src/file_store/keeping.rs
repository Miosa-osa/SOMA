//! Keeping the copy on permanent disk in step with the record it is a copy of.
//!
//! The record in the state root decides whenever there is one. The copy is read only for an
//! Instance the state root holds nothing of, which is what a reboot leaves of a state root in
//! memory. So that such a copy never gives an Instance a second machine, it is removed, durably,
//! before any record is written that no longer says the Instance waits to be restored: the
//! running machine is published after its copy is gone, and a restore that is under way has
//! replaced the copy with one that only the same restore may go on from.
//!
//! Every function here is called with the Instance's lock held, except
//! [`FileStateStore::settle_kept`], which takes it.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    time::Duration,
};

use soma::{InstanceId, StateRecord, StateRevision, StateStore as _, StateStoreFailure};

use super::{
    FileStateStore,
    barrier::Write,
    document::Document,
    failure::corrupt,
    filesystem::ensure_directory,
    kept::{self, KeptRecords},
    revision::{commit_revision, first_revision, prune_superseded, read_document, scan_revisions},
};

type Revisions = BTreeMap<StateRevision, PathBuf>;

impl FileStateStore {
    /// Keeps the records of paused sandboxes in `kept` as well, and takes back the ones this
    /// state root has lost.
    #[cfg_attr(
        not(all(target_os = "linux", target_arch = "x86_64")),
        allow(dead_code, reason = "only a KVM host publishes checkpoints")
    )]
    pub(crate) fn with_kept(mut self, kept: Option<KeptRecords>) -> Self {
        self.kept = kept;
        self
    }

    /// Brings the copies and the records in step: takes back what this state root lost, keeps
    /// what an earlier build stopped or an earlier attempt could not keep, and removes the copies
    /// whose Instance has moved on.
    ///
    /// One Instance that cannot be settled is named on the log and stops no other.
    #[cfg_attr(
        not(all(target_os = "linux", target_arch = "x86_64")),
        allow(dead_code, reason = "only a KVM host publishes checkpoints")
    )]
    pub(crate) fn settle_kept(&self) {
        let Some(kept) = &self.kept else {
            return;
        };
        let instances = match kept.candidates() {
            Ok(instances) => instances,
            Err(failure) => {
                eprintln!("soma: the records of paused sandboxes are not kept: {failure:?}");
                return;
            }
        };
        for instance in instances {
            if let Err(failure) = self.settle_one(kept, &instance) {
                let instance = instance.as_str();
                eprintln!("soma: the kept record of {instance} is not settled: {failure:?}");
            }
        }
    }

    fn settle_one(
        &self,
        kept: &KeptRecords,
        instance: &InstanceId,
    ) -> Result<(), StateStoreFailure> {
        let unsettled = self.with_instance_lock(instance, |directory| {
            self.take_back(instance, directory)?;
            Ok(out_of_step(kept, instance, directory)?.is_some())
        })?;
        if !unsettled {
            return Ok(());
        }
        // Whoever holds the turn writes against the revision it read, so the record is not moved
        // under it. The next settling finds the Instance again.
        let Some(_turn) = self.turn_within(instance, Duration::ZERO)? else {
            return Ok(());
        };
        self.with_instance_lock(instance, |directory| {
            let Some((revisions, current)) = out_of_step(kept, instance, directory)? else {
                return Ok(());
            };
            let Some(revision) = revisions.keys().next_back() else {
                return Ok(());
            };
            let next = super::next_revision(*revision)?;
            let (record, write) = (current.record.clone(), self.sync.begin());
            self.publish(instance, directory, (next, &write), Some(&current), record)?;
            prune_superseded(&revisions, next);
            Ok(())
        })
    }

    /// Writes `record` as `revision`, with its copy in step before anything can read it.
    pub(super) fn publish(
        &self,
        instance: &InstanceId,
        directory: &Path,
        (revision, write): (StateRevision, &Write<'_>),
        previous: Option<&Document>,
        record: StateRecord,
    ) -> Result<(), StateStoreFailure> {
        let document = self.with_copy(instance, previous, record)?;
        let committed = commit_revision(directory, revision, &document.encode(), write);
        if committed.is_err()
            && let (Some(kept), Some(previous)) = (&self.kept, previous)
            && previous.kept_at.is_some()
        {
            // The record is still the one before, so its copy is put back. One that cannot be is
            // put right by the next settling.
            let _ignored = kept.write(instance, &previous.record);
        }
        committed
    }

    /// Writes the copy of a record that is to be kept, and removes the copy of any other.
    ///
    /// A copy that cannot be written costs a sandbox its record after a reboot and nothing else,
    /// so it is named on the log. A copy that cannot be removed says what is no longer so, and
    /// then the record is not written either.
    fn with_copy(
        &self,
        instance: &InstanceId,
        previous: Option<&Document>,
        record: StateRecord,
    ) -> Result<Document, StateStoreFailure> {
        if let Some(kept) = self.kept.as_ref().filter(|kept| kept.keeps())
            && record.awaits_restore()
        {
            let written = kept.has_checkpoint(instance).and_then(|has| {
                if has {
                    kept.write(instance, &record)?;
                }
                Ok(has)
            });
            match written {
                Ok(true) => {
                    let path = kept.path(instance);
                    // A store with another checkpoint root made this one.
                    if let Some(other) = previous.and_then(|previous| previous.kept_at.as_ref())
                        && *other != path
                    {
                        kept::remove_at(other)?;
                    }
                    return Ok(Document {
                        record,
                        kept_at: Some(path),
                    });
                }
                Ok(false) => {}
                Err(failure) => eprintln!(
                    "soma: the paused sandbox {} would not outlive a reboot, its record could not \
                     be kept: {failure:?}",
                    instance.as_str()
                ),
            }
        }
        self.forget(instance, previous)?;
        Ok(Document {
            record,
            kept_at: None,
        })
    }

    /// Removes every copy of the record of `instance` this store knows of.
    pub(super) fn forget(
        &self,
        instance: &InstanceId,
        previous: Option<&Document>,
    ) -> Result<(), StateStoreFailure> {
        if let Some(path) = previous.and_then(|previous| previous.kept_at.as_ref()) {
            kept::remove_at(path)?;
        }
        self.kept
            .as_ref()
            .map_or(Ok(()), |kept| kept.remove(instance))
    }

    /// Puts the kept record of an Instance this state root holds nothing of back into it.
    ///
    /// A copy whose checkpoints are gone has nothing left to resume, so it goes instead.
    pub(super) fn take_back(
        &self,
        instance: &InstanceId,
        directory: &Path,
    ) -> Result<(), StateStoreFailure> {
        let Some(kept) = &self.kept else {
            return Ok(());
        };
        if super::existing_directory(directory)? && !scan_revisions(directory)?.is_empty() {
            return Ok(());
        }
        let Some(record) = kept.read(instance)? else {
            return Ok(());
        };
        if !kept.has_checkpoint(instance)? {
            return kept.remove(instance);
        }
        if !record.awaits_restore() {
            return Err(corrupt());
        }
        let write = self.sync.begin();
        ensure_directory(directory)?;
        let document = Document {
            record,
            kept_at: Some(kept.path(instance)),
        };
        let taken = commit_revision(directory, first_revision(), &document.encode(), &write);
        if taken.is_err() {
            super::remove_empty_directory(directory);
        }
        taken
    }
}

/// The record of `instance` when it has to be written again for its copy or its mark, which
/// is not when only a copy nothing marks has to go.
fn out_of_step(
    kept: &KeptRecords,
    instance: &InstanceId,
    directory: &Path,
) -> Result<Option<(Revisions, Document)>, StateStoreFailure> {
    if !super::existing_directory(directory)? {
        return Ok(None);
    }
    let revisions = scan_revisions(directory)?;
    let Some(path) = revisions.values().next_back() else {
        return Ok(None);
    };
    let current = read_document(path)?;
    let wanted =
        kept.keeps() && current.record.awaits_restore() && kept.has_checkpoint(instance)?;
    if !wanted && current.kept_at.is_none() {
        kept.remove(instance)?;
        return Ok(None);
    }
    // A copy that cannot be read is replaced or removed like one that says something else.
    let copy = kept.read(instance).unwrap_or(None);
    let in_step = wanted
        && current.kept_at.as_deref() == Some(&*kept.path(instance))
        && copy.as_ref() == Some(&current.record);
    Ok((!in_step).then_some((revisions, current)))
}
