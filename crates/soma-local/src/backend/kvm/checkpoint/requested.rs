//! The mark on a checkpoint its tenant asked for, and the limits on how many those may be.
//!
//! The mark is an extended attribute of the published directory, beside the tenant. A checkpoint
//! without one is the platform's own, or older than the mark, and counts against no limit.

use std::{fs::File, path::Path, thread, time::Duration};

use rustix::{
    fs::{XattrFlags, fgetxattr, fsetxattr},
    io::Errno,
};
use soma::{GenerationId, InstanceId, OperationId};

use super::{
    RECEIPT, configured_root,
    discard::finish_discard,
    read_bounded, rename_new,
    stage::hold_root,
    sync_directory, tenant,
    usage::{Found, of_tenant},
};
use crate::{CheckpointFailure, CheckpointLimits, CheckpointReceipt, TenantCheckpointFailure};

const ATTRIBUTE: &str = "user.soma.requested";
/// How often, and how far apart, the removal of a refused checkpoint asks for the restore lease.
const LEASE_ATTEMPTS: u32 = 20;
const LEASE_PAUSE: Duration = Duration::from_millis(50);

/// Whether the tenant asked for the checkpoint whose directory this is.
pub(super) fn is_marked(directory: &File) -> std::io::Result<bool> {
    match fgetxattr(directory, ATTRIBUTE, &mut [0_u8; 1]) {
        Ok(_) | Err(Errno::RANGE) => Ok(true),
        Err(Errno::NODATA | Errno::OPNOTSUPP) => Ok(false),
        Err(error) => Err(error.into()),
    }
}

fn mark(path: &Path) -> std::io::Result<()> {
    let directory = tenant::open(path)?.ok_or(std::io::ErrorKind::NotFound)?;
    match fsetxattr(&directory, ATTRIBUTE, b"1", XattrFlags::CREATE) {
        Ok(()) => directory.sync_all(),
        Err(Errno::EXIST) => Ok(()),
        Err(error) => Err(error.into()),
    }
}

/// Refuses, before the guest is touched, a capture the tenant has no room left for.
///
/// Answers whether the checkpoint is published already, which a repeat of its request finds.
pub(crate) fn admit_requested(
    instance: &InstanceId,
    checkpoint: &OperationId,
    tenant: &str,
    limits: CheckpointLimits,
) -> Result<bool, TenantCheckpointFailure> {
    admit_in(
        &configured_root()?,
        &name(instance, checkpoint),
        tenant,
        limits,
    )
}

fn admit_in(
    root: &Path,
    name: &str,
    tenant: &str,
    limits: CheckpointLimits,
) -> Result<bool, TenantCheckpointFailure> {
    if root
        .join(name)
        .try_exists()
        .map_err(|_| CheckpointFailure::Storage)?
    {
        return Ok(true);
    }
    if limits != CheckpointLimits::default() {
        let kept = of_tenant(root, tenant).map_err(|_| CheckpointFailure::Storage)?;
        // One byte is the least a capture can add.
        room(&kept, limits, 1)?;
    }
    Ok(false)
}

/// Marks a published checkpoint as asked for, unless that takes the tenant over a limit.
///
/// Every settlement on the host is done under the root's lock, so two captures cannot both take
/// the last place.
pub(crate) fn settle_requested(
    instance: &InstanceId,
    checkpoint: &OperationId,
    tenant: &str,
    limits: CheckpointLimits,
) -> Result<(), TenantCheckpointFailure> {
    settle_in(
        &configured_root()?,
        &name(instance, checkpoint),
        tenant,
        limits,
    )
}

fn settle_in(
    root: &Path,
    name: &str,
    tenant: &str,
    limits: CheckpointLimits,
) -> Result<(), TenantCheckpointFailure> {
    let path = root.join(name);
    if limits == CheckpointLimits::default() {
        // Nothing depends on the mark yet, so a host that cannot keep it captures as before.
        let settled = hold_root(root).and_then(|_gate| {
            tenant::record(&path, || Some(tenant.to_owned()))?;
            mark(&path)
        });
        if let Err(error) = settled {
            // Another attempt of the same request can have been refused and taken it back.
            if !path.try_exists().map_err(|_| CheckpointFailure::Storage)? {
                return Err(CheckpointFailure::Unconfirmed.into());
            }
            eprintln!("soma: a checkpoint is not marked as asked for: {error}");
        }
        return Ok(());
    }
    let storage = |_| CheckpointFailure::Storage;
    let _gate = hold_root(root).map_err(storage)?;
    let directory = tenant::open(&path)
        .map_err(storage)?
        .ok_or(CheckpointFailure::Unconfirmed)?;
    if is_marked(&directory).map_err(storage)? {
        return Ok(());
    }
    tenant::record(&path, || Some(tenant.to_owned())).map_err(storage)?;
    let kept = of_tenant(root, tenant).map_err(storage)?;
    let own = kept.iter().find(|(found, _)| found.path == path);
    let (_, own) = own.ok_or(CheckpointFailure::Storage)?;
    room(&kept, limits, *own)?;
    Ok(mark(&path).map_err(storage)?)
}

/// Removes a checkpoint whose request is refused, unless it has been marked meanwhile: another
/// attempt of the same request then found room for it and has answered with it.
///
/// `lease` keeps restores of the sandbox away. While one runs the checkpoint cannot go, and a
/// tenant can always have one running, so a checkpoint that stays is marked: it counts, and the
/// tenant that is over its limit gets no other until it discards one.
pub(crate) fn take_back(
    receipt: &CheckpointReceipt,
    lease: impl FnMut() -> Result<File, CheckpointFailure>,
) -> Result<(), CheckpointFailure> {
    take_back_or_count(&configured_root()?, receipt, lease)
}

fn take_back_or_count(
    root: &Path,
    receipt: &CheckpointReceipt,
    mut lease: impl FnMut() -> Result<File, CheckpointFailure>,
) -> Result<(), CheckpointFailure> {
    let mut leased = lease();
    for _ in 1..LEASE_ATTEMPTS {
        if leased.is_ok() {
            break;
        }
        thread::sleep(LEASE_PAUSE);
        leased = lease();
    }
    let removed = leased.and_then(|_lease| take_back_in(root, receipt));
    if removed.is_err() {
        let path = root.join(name(&receipt.instance_id, &receipt.checkpoint_id));
        let counted = hold_root(root).and_then(|_gate| mark(&path));
        // One that is no longer published is gone, or is removed with the next discard.
        if let Err(error) = counted
            && error.kind() != std::io::ErrorKind::NotFound
        {
            eprintln!("soma: a refused checkpoint is kept and counts against no limit: {error}");
        }
    }
    removed
}

fn take_back_in(root: &Path, receipt: &CheckpointReceipt) -> Result<(), CheckpointFailure> {
    let (instance, checkpoint) = (&receipt.instance_id, &receipt.checkpoint_id);
    let storage = |_| CheckpointFailure::Storage;
    let digest =
        GenerationId::new(receipt.state_digest.clone()).map_err(|_| CheckpointFailure::Storage)?;
    let key = name(instance, checkpoint);
    let path = root.join(&key);
    // Settlements wait for the decision and the rename, and not for the files to go.
    let gate = hold_root(root).map_err(storage)?;
    let Some(directory) = tenant::open(&path).map_err(storage)? else {
        return Ok(());
    };
    if is_marked(&directory).map_err(storage)? {
        return Ok(());
    }
    let published: CheckpointReceipt = serde_json::from_slice(&read_bounded(&path.join(RECEIPT))?)
        .map_err(|_| CheckpointFailure::Storage)?;
    if published.state_digest != receipt.state_digest {
        return Ok(());
    }
    rename_new(&path, &root.join(format!(".discarded-{key}")))?;
    sync_directory(root)?;
    drop(gate);
    finish_discard(root, instance, checkpoint, &digest)?;
    sync_directory(root)
}

/// Refuses one checkpoint more, of `bytes`, that would take the tenant that has `kept` over a
/// limit.
fn room(
    kept: &[(Found, u64)],
    limits: CheckpointLimits,
    bytes: u64,
) -> Result<(), TenantCheckpointFailure> {
    let requested = kept.iter().filter(|(found, _)| found.requested);
    let (count, held) = requested.fold((1_u64, bytes), |(count, held), (_, bytes)| {
        (count + 1, held.saturating_add(*bytes))
    });
    if let Some(most) = limits.max_count.filter(|most| count > *most) {
        return Err(TenantCheckpointFailure::TooMany(most));
    }
    if let Some(most) = limits.max_bytes.filter(|most| held > *most) {
        return Err(TenantCheckpointFailure::TooLarge(most));
    }
    Ok(())
}

fn name(instance: &InstanceId, checkpoint: &OperationId) -> String {
    format!("{}.{}", instance.as_str(), checkpoint.as_str())
}

#[cfg(test)]
mod tests;
