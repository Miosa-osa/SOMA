//! The disk space the published checkpoints of a host take, and whose they are.
//!
//! A checkpoint's disks are clones, so two checkpoints of one sandbox, or of a sandbox and its
//! fork, can hold the same blocks. The filesystem counts such blocks in every file that names
//! them; here they count once, at the oldest checkpoint of the tenant that has them. When that
//! one is discarded they count at the next. Blocks shared with anything that is no checkpoint,
//! such as the disk of the running sandbox, count here: discarding that leaves them to the
//! checkpoint.

use std::{
    collections::BTreeMap,
    fs,
    io::{self, ErrorKind},
    ops::Range,
    os::{fd::AsFd as _, unix::fs::MetadataExt as _},
    path::{Path, PathBuf},
    time::SystemTime,
};

use soma::{InstanceId, OperationId};
use soma_storage::fiemap::shared_ranges;

use super::{
    OVERLAY, RECEIPT, VOLUME, configured_root, open_private, read_bounded, requested, tenant,
};
use crate::{CheckpointFailure, CheckpointReceipt, CheckpointsOf, KeptCheckpoint};

/// `st_blocks` counts in this unit on every filesystem.
const BLOCK: u64 = 512;

/// One published checkpoint, known by its name and its marks alone.
pub(super) struct Found {
    pub(super) path: PathBuf,
    instance: InstanceId,
    checkpoint: OperationId,
    tenant: Option<String>,
    pub(super) requested: bool,
    published: SystemTime,
}

/// Lists checkpoints with the disk space each takes, oldest first within a tenant.
pub(crate) fn kept_checkpoints(
    of: CheckpointsOf<'_>,
) -> Result<Vec<KeptCheckpoint>, CheckpointFailure> {
    match configured_root() {
        Ok(root) => kept_in(&root, of),
        Err(CheckpointFailure::Unsupported) => Ok(Vec::new()),
        Err(failure) => Err(failure),
    }
}

fn kept_in(root: &Path, of: CheckpointsOf<'_>) -> Result<Vec<KeptCheckpoint>, CheckpointFailure> {
    let storage = |_| CheckpointFailure::Storage;
    let mut kept = Vec::new();
    for holder in holders(root).map_err(storage)?.into_values() {
        if !holder.iter().any(|found| listed(found, of)) {
            continue;
        }
        for (found, disk_bytes) in measured(holder).map_err(storage)? {
            if !listed(&found, of) {
                continue;
            }
            let Some(receipt) = receipt(&found)? else {
                continue;
            };
            kept.push(KeptCheckpoint {
                receipt,
                tenant: found.tenant,
                disk_bytes,
                tenant_requested: found.requested,
            });
        }
    }
    Ok(kept)
}

fn listed(found: &Found, of: CheckpointsOf<'_>) -> bool {
    match of {
        CheckpointsOf::Everyone => true,
        CheckpointsOf::Tenant(tenant) => found.tenant.as_deref() == Some(tenant),
        CheckpointsOf::Instance(instance) => &found.instance == instance,
    }
}

/// The receipt a checkpoint was published with, or `None` once it has been discarded.
fn receipt(found: &Found) -> Result<Option<CheckpointReceipt>, CheckpointFailure> {
    let read = read_bounded(&found.path.join(RECEIPT)).and_then(|bytes| {
        serde_json::from_slice::<CheckpointReceipt>(&bytes).map_err(|_| CheckpointFailure::Storage)
    });
    match read {
        Ok(receipt)
            if receipt.instance_id == found.instance
                && receipt.checkpoint_id == found.checkpoint =>
        {
            Ok(Some(receipt))
        }
        _ if matches!(found.path.try_exists(), Ok(false)) => Ok(None),
        _ => Err(CheckpointFailure::Storage),
    }
}

/// Every checkpoint `tenant` keeps under `root`, with the disk space each takes.
pub(super) fn of_tenant(root: &Path, tenant: &str) -> io::Result<Vec<(Found, u64)>> {
    let kept = holders(root)?.remove(&Holder::Tenant(tenant.to_owned()));
    measured(kept.unwrap_or_default())
}

/// Whose blocks are counted together. A checkpoint with no recorded tenant shares with the
/// others of its sandbox that have none.
#[derive(Eq, Ord, PartialEq, PartialOrd)]
enum Holder {
    Tenant(String),
    Sandbox(String),
}

fn holders(root: &Path) -> io::Result<BTreeMap<Holder, Vec<Found>>> {
    let mut holders: BTreeMap<Holder, Vec<Found>> = BTreeMap::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let name = entry.file_name();
        // Captures, imports and discards under way have a name that starts with a dot.
        let named = name.to_str().and_then(|name| name.split_once('.'));
        let Some((Ok(instance), Ok(checkpoint))) = named.map(|(instance, checkpoint)| {
            (InstanceId::new(instance), OperationId::new(checkpoint))
        }) else {
            continue;
        };
        let path = entry.path();
        let Some(found) = find(path, instance, checkpoint)? else {
            continue;
        };
        let holder = found.tenant.clone().map_or_else(
            || Holder::Sandbox(found.instance.as_str().to_owned()),
            Holder::Tenant,
        );
        holders.entry(holder).or_default().push(found);
    }
    Ok(holders)
}

fn find(path: PathBuf, instance: InstanceId, checkpoint: OperationId) -> io::Result<Option<Found>> {
    let Some(directory) = tenant::open(&path)? else {
        return Ok(None);
    };
    let Some(published) = present(fs::symlink_metadata(path.join(RECEIPT)))? else {
        return Ok(None);
    };
    Ok(Some(Found {
        tenant: tenant::read(&directory)?,
        requested: requested::is_marked(&directory)?,
        published: published.modified()?,
        path,
        instance,
        checkpoint,
    }))
}

/// Measures the checkpoints one tenant holds, oldest first.
fn measured(mut kept: Vec<Found>) -> io::Result<Vec<(Found, u64)>> {
    kept.sort_unstable_by(|a, b| (a.published, &a.path).cmp(&(b.published, &b.path)));
    let mut counted = Counted::default();
    kept.into_iter()
        .map(|found| {
            let bytes = allocated(&found.path)?.saturating_sub(shared(&found.path, &mut counted)?);
            Ok((found, bytes))
        })
        .collect()
}

/// The blocks the files of `directory` name, shared ones included.
fn allocated(directory: &Path) -> io::Result<u64> {
    let Some(entries) = present(fs::read_dir(directory))? else {
        return Ok(0);
    };
    let mut bytes = 0_u64;
    for entry in entries {
        if let Some(meta) = present(entry?.metadata())?
            && meta.is_file()
        {
            bytes = bytes.saturating_add(meta.blocks().saturating_mul(BLOCK));
        }
    }
    Ok(bytes)
}

/// How much of `directory` lies in blocks an older checkpoint was already counted for. Only the
/// disks are cloned; memory is written by each capture.
fn shared(directory: &Path, counted: &mut Counted) -> io::Result<u64> {
    let mut bytes = 0_u64;
    for name in [OVERLAY, VOLUME] {
        let path = directory.join(name);
        if present(fs::symlink_metadata(&path))?.is_none() {
            continue;
        }
        let Ok(file) = open_private(&path) else {
            continue;
        };
        match shared_ranges(file.as_fd()) {
            Ok(ranges) => {
                for range in ranges {
                    bytes = bytes.saturating_add(counted.add(range));
                }
            }
            // A filesystem that cannot say where blocks are shares none.
            Err(error) if matches!(error.raw_os_error(), Some(libc::EOPNOTSUPP | libc::ENOTTY)) => {
            }
            Err(error) => return Err(error),
        }
    }
    Ok(bytes)
}

fn present<T>(found: io::Result<T>) -> io::Result<Option<T>> {
    match found {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        found => found.map(Some),
    }
}

/// The places on the device already counted, as ranges that neither touch nor overlap.
#[derive(Default)]
struct Counted(BTreeMap<u64, u64>);

impl Counted {
    /// Counts `range` in, and answers how many bytes of it were there before.
    fn add(&mut self, range: Range<u64>) -> u64 {
        let (mut start, mut end) = (range.start, range.end);
        let mut before = 0_u64;
        while let Some((&from, &to)) = self.0.range(..=end).next_back()
            && to >= start
        {
            let overlap = to.min(range.end).saturating_sub(from.max(range.start));
            before = before.saturating_add(overlap);
            self.0.remove(&from);
            start = start.min(from);
            end = end.max(to);
        }
        if start < end {
            self.0.insert(start, end);
        }
        before
    }
}

#[cfg(test)]
pub(super) mod tests;
