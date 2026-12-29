//! The mark on a checkpoint its tenant asked for, and the limits on how many those may be.
//!
//! The mark is an extended attribute of the published directory, beside the tenant. A checkpoint
//! without one is the platform's own, or older than the mark, and counts against no limit.

use std::{fs::File, path::Path};

use rustix::{
    fs::{XattrFlags, fgetxattr, fsetxattr},
    io::Errno,
};
use soma::{InstanceId, OperationId};

use super::{
    configured_root,
    stage::hold_root,
    tenant,
    usage::{Found, of_tenant},
};
use crate::{CheckpointFailure, CheckpointLimits, TenantCheckpointFailure};

const ATTRIBUTE: &str = "user.soma.requested";

/// Whether the tenant asked for the checkpoint whose directory this is.
pub(super) fn is_marked(directory: &File) -> std::io::Result<bool> {
    match fgetxattr(directory, ATTRIBUTE, &mut [0_u8; 1]) {
        Ok(_) | Err(Errno::RANGE) => Ok(true),
        Err(Errno::NODATA | Errno::OPNOTSUPP) => Ok(false),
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
    let marked = || -> std::io::Result<()> {
        let directory = tenant::open(&path)?.ok_or(std::io::ErrorKind::NotFound)?;
        match fsetxattr(&directory, ATTRIBUTE, b"1", XattrFlags::CREATE) {
            Ok(()) => directory.sync_all(),
            Err(Errno::EXIST) => Ok(()),
            Err(error) => Err(error.into()),
        }
    };
    if limits == CheckpointLimits::default() {
        // Nothing depends on the mark yet, so a host that cannot keep it captures as before.
        if let Err(error) =
            tenant::record(&path, || Some(tenant.to_owned())).and_then(|()| marked())
        {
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
    Ok(marked().map_err(storage)?)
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
