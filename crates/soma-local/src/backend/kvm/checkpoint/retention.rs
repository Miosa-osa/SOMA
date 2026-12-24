//! Holds derived from the same private namespace that publishes checkpoint receipts.

use std::{fs, path::Path};

use soma::{GenerationId, InstanceId, OperationId};

use crate::CheckpointFailure;

use super::{RECEIPT, configured_root, read_bounded, read_published};

pub(in crate::backend) fn retains_stopped_checkpoint(
    instance: &InstanceId,
    generation: &GenerationId,
) -> Result<bool, CheckpointFailure> {
    let mut retained = false;
    visit(Some(instance), |path, instance, operation| {
        retained = read_published(path, instance, generation, operation)?.is_some();
        Ok(!retained)
    })?;
    Ok(retained)
}

pub(in crate::backend::kvm) fn generation_holds()
-> Result<Vec<(InstanceId, GenerationId)>, CheckpointFailure> {
    let mut holds = Vec::new();
    visit(None, |path, instance, operation| {
        let receipt: crate::CheckpointReceipt =
            serde_json::from_slice(&read_bounded(&path.join(RECEIPT))?)
                .map_err(|_| CheckpointFailure::Storage)?;
        let generation = receipt.generation_id;
        if read_published(path, instance, &generation, operation)?.is_some() {
            holds.push((instance.clone(), generation));
        }
        Ok(true)
    })?;
    holds.sort_unstable_by(|a, b| (a.0.as_str(), a.1.as_str()).cmp(&(b.0.as_str(), b.1.as_str())));
    holds.dedup();
    Ok(holds)
}

/// The checkpoints `instance` has published, with the state digest each was published under.
///
/// A destroyed Instance can never be restored or forked again, so its checkpoints are discarded
/// with it rather than left on the encrypted root for nothing to ever reclaim.
pub(crate) fn published_checkpoints(
    instance: &InstanceId,
) -> Result<Vec<(OperationId, GenerationId)>, CheckpointFailure> {
    match configured_root() {
        Ok(root) => published_in(&root, instance),
        Err(CheckpointFailure::Unsupported) => Ok(Vec::new()),
        Err(failure) => Err(failure),
    }
}

/// The receipt of every checkpoint `instance` has published, as each was written at capture.
///
/// A receipt that names another Instance or checkpoint than the directory holding it is a
/// storage failure rather than an entry: a caller reconciles against this list, and discards by
/// what it reads here.
pub(crate) fn published_receipts(
    instance: &InstanceId,
) -> Result<Vec<crate::CheckpointReceipt>, CheckpointFailure> {
    match configured_root() {
        Ok(root) => receipts_in(&root, instance, true),
        Err(CheckpointFailure::Unsupported) => Ok(Vec::new()),
        Err(failure) => Err(failure),
    }
}

/// Whether `instance` has a published checkpoint, for a destroy that must keep its record if so.
///
/// An unreadable store, or an entry of this Instance that cannot be read, is a failure and never
/// "none": the caller is about to destroy what the checkpoints are restored from.
pub(crate) fn has_published(instance: &InstanceId) -> Result<bool, CheckpointFailure> {
    match configured_root() {
        Ok(root) => has_published_in(&root, instance),
        Err(CheckpointFailure::Unsupported) => Ok(false),
        Err(failure) => Err(failure),
    }
}

fn has_published_in(root: &Path, instance: &InstanceId) -> Result<bool, CheckpointFailure> {
    published_in(root, instance).map(|published| !published.is_empty())
}

fn published_in(
    root: &Path,
    instance: &InstanceId,
) -> Result<Vec<(OperationId, GenerationId)>, CheckpointFailure> {
    receipts_in(root, instance, false)?
        .into_iter()
        .map(|receipt| {
            let digest =
                GenerationId::new(receipt.state_digest).map_err(|_| CheckpointFailure::Storage)?;
            Ok((receipt.checkpoint_id, digest))
        })
        .collect()
}

/// Reads every published receipt of `instance`; `exact` refuses one filed under another name.
fn receipts_in(
    root: &Path,
    instance: &InstanceId,
    exact: bool,
) -> Result<Vec<crate::CheckpointReceipt>, CheckpointFailure> {
    let mut published = Vec::new();
    visit_in(root, Some(instance), |path, instance, operation| {
        let mut receipt: crate::CheckpointReceipt =
            serde_json::from_slice(&read_bounded(&path.join(RECEIPT))?)
                .map_err(|_| CheckpointFailure::Storage)?;
        if exact && (&receipt.instance_id != instance || &receipt.checkpoint_id != operation) {
            return Err(CheckpointFailure::Storage);
        }
        // The directory name is the identity a discard is addressed by.
        receipt.checkpoint_id = operation.clone();
        published.push(receipt);
        Ok(true)
    })?;
    published.sort_unstable_by(|a, b| a.checkpoint_id.as_str().cmp(b.checkpoint_id.as_str()));
    Ok(published)
}

fn visit(
    filter: Option<&InstanceId>,
    publication: impl FnMut(&Path, &InstanceId, &OperationId) -> Result<bool, CheckpointFailure>,
) -> Result<(), CheckpointFailure> {
    match configured_root() {
        Ok(root) => visit_in(&root, filter, publication),
        Err(CheckpointFailure::Unsupported) => Ok(()),
        Err(failure) => Err(failure),
    }
}

fn visit_in(
    root: &Path,
    filter: Option<&InstanceId>,
    mut publication: impl FnMut(&Path, &InstanceId, &OperationId) -> Result<bool, CheckpointFailure>,
) -> Result<(), CheckpointFailure> {
    for result in fs::read_dir(root).map_err(|_| CheckpointFailure::Storage)? {
        let entry = result.map_err(|_| CheckpointFailure::Storage)?;
        let file_name = entry.file_name();
        let name = file_name.to_str();
        if name.is_some_and(|name| name.starts_with(".staging-") || name.starts_with(".discarded-"))
        {
            continue;
        }
        let split = name.and_then(|name| name.split_once('.'));
        // The filter comes before any judgement of the name. An entry that is not this Instance's,
        // whatever it is, says nothing of what this Instance published and must not fail its
        // listing; one filed under this Instance is held to every rule below.
        if filter.is_some_and(|filter| split.map(|(instance, _)| instance) != Some(filter.as_str()))
        {
            continue;
        }
        let (instance, operation) = split.ok_or(CheckpointFailure::Storage)?;
        let instance = InstanceId::new(instance).map_err(|_| CheckpointFailure::Storage)?;
        let operation = OperationId::new(operation).map_err(|_| CheckpointFailure::Storage)?;
        if !entry
            .file_type()
            .map_err(|_| CheckpointFailure::Storage)?
            .is_dir()
        {
            return Err(CheckpointFailure::Storage);
        }
        if !publication(&entry.path(), &instance, &operation)? {
            break;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
