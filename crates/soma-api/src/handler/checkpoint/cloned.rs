//! The volume a fork's child receives, and whose it is.
//!
//! A host copies the durable volume of a checkpoint for the child. No attach is sent for that
//! copy, so the fork itself records its owner, as an attach does for a volume it creates.
//!
//! The owner is recorded before the launch, and a fork that cannot record it is not launched, so
//! every copy has its owner whatever becomes of the launch, the host's process or the answer.
//! Nothing here takes the record back: a copy can still be on its way when the fork has failed.
//! [`super::super::ended`] forgets it together with the child's own owner, once the host says that
//! the volume is not there and none is being made.

use std::time::Duration;

use soma::{BackendFailureKind, InstanceId, ManagedFailure, OperationId};
use soma_hostd::{FailureCode, VolumeId};

use crate::{
    envelope::ApiError,
    facade::SandboxFacade,
    failure::managed_error,
    owners::{Access, Resource},
    report::VolumeReady,
    tenant::TenantId,
    volumes::{VOLUME_DEVICE, VolumeFailure},
};

use super::super::scope;

/// How long a fork waits to hear which volume its child already has.
///
/// The fork cannot do without the answer, and the copy it asks for next takes the same daemon far
/// longer. A daemon that is busy with its disk is given the time to answer.
const ANSWER_LIMIT: Duration = Duration::from_secs(30);

/// The volume a fork into `child` makes, as the owner records name it.
pub(in crate::handler) fn volume_of(child: &InstanceId) -> Option<String> {
    let child = soma_hostd::InstanceId::from_hex(child.as_str()).ok()?;
    VolumeId::of_fork(child).ok().map(|volume| volume.hex())
}

/// Records `tenant` as the owner of the volume that a fork of `checkpoint` into `child` makes, and
/// answers whether the checkpoint is known to have a durable volume to copy.
///
/// Nothing is recorded for a checkpoint without a durable volume, nor while a volume is already
/// bound to `child`. That is the one an earlier attempt recorded, or, after a reboot cleared the
/// owner records, possibly another tenant's; [`bound`] decides once the fork has succeeded.
///
/// # Errors
///
/// Refuses the fork, which has not begun, when the host does not say what `child` has, when the
/// volume is another tenant's or is on this host for another sandbox, whose tenant a reboot may have
/// left unrecorded, or when the owner cannot be written.
pub(super) fn claim<F: SandboxFacade + ?Sized>(
    facade: &mut F,
    (source, checkpoint): (&InstanceId, &OperationId),
    child: &InstanceId,
    tenant: &TenantId,
) -> Result<bool, ApiError> {
    let copies = copies_a_volume(facade, source, checkpoint);
    if copies == Some(false) {
        return Ok(false);
    }
    let known = copies.is_some();
    let Some(volume) = volume_of(child) else {
        return Ok(known);
    };
    let unbound = match facade.volume_owned(child.as_str(), Some(ANSWER_LIMIT)) {
        Ok(Some(_)) => return Ok(known),
        // Its own tenant may have moved the copy of an earlier fork, which is then repeated.
        Ok(None) if recorded(facade, &volume, tenant)? => return Ok(known),
        Ok(None) => facade.volume_gone(&volume, ANSWER_LIMIT),
        Err(failure) => Err(failure),
    };
    match unbound {
        Ok(true) => scope::claim(facade, Resource::Volume, &volume, tenant).map(|_| known),
        Ok(false) => Err(scope::held(Resource::Volume)),
        // The same fork is already at work: named and retryable as when the launch finds it so.
        Err(VolumeFailure::Refused(code))
            if FailureCode::from_wire(code) == Some(FailureCode::VolumeBusy) =>
        {
            Err(managed_error(&ManagedFailure::Backend(
                BackendFailureKind::VolumeBusy,
            )))
        }
        Err(failure) => Err(failure.refusal()),
    }
}

/// The volume the fork that succeeded left bound to `child`, as its answer names it.
///
/// `copies` is what [`claim`] answered. The store gives a fork that copies a volume one that was there
/// before only when it was made for the same child from the same checkpoint, so one that nobody owns
/// is this tenant's. Any other fork is launched without asking the store, and a volume `child` has
/// may be another tenant's from before a reboot. One that is not recorded as this tenant's is not
/// named, as a stop does not name it. Nor is one the host could not be asked about: the machine runs
/// all the same, and the same fork sent again names it.
pub(super) fn bound<F: SandboxFacade + ?Sized>(
    facade: &mut F,
    child: &InstanceId,
    copies: bool,
    tenant: &TenantId,
) -> Option<VolumeReady> {
    let bound = facade.volume_owned(child.as_str(), None).ok()??;
    if copies && volume_of(child).is_some_and(|copy| copy.eq_ignore_ascii_case(&bound.volume)) {
        // A record that another tenant holds, or that could not be written, is read below.
        let _ignored = scope::claim(facade, Resource::Volume, &bound.volume, tenant);
    }
    let named = scope::owns(facade, Resource::Volume, &bound.volume, tenant);
    matches!(named, Ok(true)).then(|| VolumeReady {
        volume_id: bound.volume.to_ascii_lowercase(),
        state: bound.state,
        device: VOLUME_DEVICE,
    })
}

/// Whether `volume` is already recorded as `tenant`'s own.
fn recorded<F: SandboxFacade + ?Sized>(
    facade: &F,
    volume: &str,
    tenant: &TenantId,
) -> Result<bool, ApiError> {
    facade.owners().map_or(Ok(true), |owners| {
        owners
            .access(Resource::Volume, volume, tenant.as_str())
            .map(|access| access == Access::Owner)
            .map_err(|_| scope::unavailable())
    })
}

/// Whether a fork of `checkpoint` copies a durable volume, or `None` when the checkpoints of
/// `source` cannot be read. One that is not there is refused by the launch itself.
fn copies_a_volume<F: SandboxFacade + ?Sized>(
    facade: &mut F,
    source: &InstanceId,
    checkpoint: &OperationId,
) -> Option<bool> {
    facade.checkpoints(source).ok().map(|published| {
        published.iter().any(|receipt| {
            &receipt.checkpoint_id == checkpoint
                && receipt
                    .volume
                    .as_ref()
                    .is_some_and(|volume| volume.volume_id.is_some())
        })
    })
}
