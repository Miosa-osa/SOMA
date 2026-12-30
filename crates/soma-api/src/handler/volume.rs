//! Binding the volume a start names to the file the host has for its Instance.
//!
//! It lives apart from the route handlers so the handler file stays inside the source budget; the
//! decision it makes is one rule, stated once, and it is the rule that keeps a launch from
//! writing a disk the caller did not name.

use soma::{ManagedFailure, ManagedStateError};

use crate::envelope::ApiError;
use crate::facade::{SandboxFacade, VolumeFailure};
use crate::failure::managed_error;
use crate::owners::Resource;
use crate::report::{ExtraVolumeReady, VolumeReady};
use crate::tenant::TenantId;
use crate::volumes::{
    FsckReport, VOLUME_DEVICE, VolumeBody, VolumeOperation, extra_volume_refusal,
};

use super::scope;

/// The volume attachment one start binds, from the volume the host has for this Instance.
///
/// # Errors
///
/// Returns the host's typed refusal, or a conflict when the caller named a volume the host does
/// not have attached to this Instance, or when a restore of the Instance is unfinished.
pub(super) fn binding<F: SandboxFacade + ?Sized>(
    facade: &mut F,
    instance: &soma::InstanceId,
    named: &str,
) -> Result<(soma::VolumeAttachment, FsckReport), ApiError> {
    let mismatch = || {
        ApiError::new(
            409,
            "volume_instance_mismatch",
            "the volume named is not the one attached to this Instance",
            false,
        )
    };
    let volume = soma_hostd::VolumeId::from_hex(named).map_err(|_| mismatch())?;
    // Opening the volume hands its disk out, and a restore that was cut off can be undone only
    // while nobody else had it. The engine would refuse this start as well, but only afterwards.
    if facade
        .unfinished_restore(instance, volume.as_bytes())
        .map_err(|failure| managed_error(&failure))?
    {
        return Err(managed_error(&ManagedFailure::State(
            ManagedStateError::OperationConflict,
        )));
    }
    let binding = facade
        .volume_binding(instance.as_str())
        .map_err(VolumeFailure::refusal)?;
    if !binding.volume.eq_ignore_ascii_case(named) {
        return Err(mismatch());
    }
    let id = soma_hostd::VolumeId::from_hex(&binding.volume)
        .map_err(|_| ApiError::invalid("the host reported a volume identity it cannot carry"))?;
    // The repair this start ran travels back with the volume, so the control plane can record
    // when its data was repaired and why rather than only that the sandbox is up.
    Ok((
        soma::VolumeAttachment::new(*id.as_bytes(), binding.path),
        binding.fsck,
    ))
}

/// Detaches the volume one stop was running with, and reports it in the stop's answer.
///
/// A volume recorded as anybody else's is neither touched nor named.
///
/// A stop is a clean detach followed by destroying the machine, so the machine stops first and
/// the volume is released after it: a detach that fails leaves the sandbox stopped with its disk
/// intact, which is the state a retry can finish from.
///
/// # Errors
///
/// Returns the host's typed refusal, and anything that is not "this Instance has no volume".
pub(super) fn detach_for_stop<F: SandboxFacade + ?Sized>(
    facade: &mut F,
    instance: &soma::InstanceId,
    operation: &soma::OperationId,
    tenant: &TenantId,
) -> Result<Option<VolumeReady>, ApiError> {
    let Some(owned) = facade
        .volume_owned(instance.as_str(), None)
        .map_err(VolumeFailure::refusal)?
    else {
        return Ok(None);
    };
    // The host finds the volume by the Instance alone. After a reboot has cleared the owner
    // records, a sandbox of one tenant can carry the identity another tenant's volume is bound to.
    if !scope::owns(facade, Resource::Volume, &owned.volume, tenant)? {
        return Ok(None);
    }
    // A start of the same sandbox may have the volume by now. After it the host refuses to detach
    // what the new machine holds, and until then it would not.
    let _alone = super::volumes::changing(facade, &owned.volume)?;
    // The detach is keyed by the stop's own operation, so a replayed stop replays the same detach
    // rather than asking the store for a second one under a fresh identity. The fingerprint is
    // derived from the same two values for the same reason: the store refuses a changed intent.
    let detach = VolumeBody {
        operation_id: derived("operation", operation.as_str()),
        instance_id: instance.as_str().to_owned(),
        volume_id: owned.volume.clone(),
        request_fingerprint: derived("fingerprint", operation.as_str()),
        ..VolumeBody::default()
    };
    facade
        .volume(VolumeOperation::Detach, &detach)
        .map_err(VolumeFailure::refusal)?;
    Ok(Some(VolumeReady {
        volume_id: owned.volume.to_ascii_lowercase(),
        state: "detached",
        device: VOLUME_DEVICE,
    }))
}

/// Detaches every portable extra data volume (`VolumeKind::Data`) still bound to `instance` after
/// a stop, WITHOUT deleting any volume.
pub(super) fn detach_data_volumes_for_stop<F: SandboxFacade + ?Sized>(
    facade: &mut F,
    instance: &soma::InstanceId,
    operation: &soma::OperationId,
    tenant: &TenantId,
) -> Result<Vec<ExtraVolumeReady>, ApiError> {
    let entries = facade
        .data_volumes_for_instance(instance.as_str())
        .map_err(VolumeFailure::refusal)?;
    if entries.is_empty() {
        return Ok(Vec::new());
    }
    let Ok(host_instance) = soma_hostd::InstanceId::from_hex(instance.as_str()) else {
        return Ok(Vec::new());
    };
    let mut released = Vec::with_capacity(entries.len());
    for entry in entries {
        let vol_hex = entry.volume.hex();
        if !scope::owns(facade, Resource::Volume, &vol_hex, tenant)? {
            continue;
        }
        let _alone = super::volumes::changing(facade, &vol_hex)?;
        let seed = format!("{}:{}:{}", operation.as_str(), vol_hex, entry.slot);
        let Ok(op_id) = soma_hostd::OperationId::from_hex(&derived("data-op", &seed)) else {
            continue;
        };
        let Ok(fp) = soma_hostd::RequestFingerprint::from_hex(&derived("fingerprint", &seed))
        else {
            continue;
        };
        let slot_req = soma_hostd::DataVolumeSlotRequest {
            operation: op_id,
            instance: host_instance,
            volume: entry.volume,
            fingerprint: fp,
            slot: entry.slot,
            tenant: entry.tenant,
        };
        let detached = facade
            .detach_data_volume(instance, &slot_req)
            .map_err(extra_volume_refusal)?;
        released.push(ExtraVolumeReady {
            volume_id: detached.volume_id,
            slot: detached.slot,
            device: detached.device,
            mount_point: detached.mount_point,
            read_only: detached.read_only,
            size_bytes: Some(entry.size_bytes),
            state: detached.state,
        });
    }
    Ok(released)
}

/// Releases the volume a destroyed sandbox was running with, which nobody else detaches once the
/// sandbox is gone. The sandbox's owner stays recorded while the volume is bound to its identity
/// ([`super::ended`]).
///
/// The sandbox is gone whatever the host answers, so a detach that fails is logged and the destroy
/// still answers what happened. The volume's owner can detach or destroy it by name afterwards.
pub(super) fn detach_for_destroy<F: SandboxFacade + ?Sized>(
    facade: &mut F,
    instance: &soma::InstanceId,
    operation: &soma::OperationId,
    tenant: &TenantId,
) {
    if let Err(error) = detach_for_stop(facade, instance, operation, tenant) {
        eprintln!(
            "soma-api: the volume of destroyed sandbox {} was not detached: {}",
            instance.as_str(),
            error.body().code
        );
    }
    if let Err(error) = detach_data_volumes_for_stop(facade, instance, operation, tenant) {
        eprintln!(
            "soma-api: extra data volumes of destroyed sandbox {} were not detached: {}",
            instance.as_str(),
            error.body().code
        );
    }
}

/// One identity a stop's detach is derived under: 32 hexadecimal characters for an operation and
/// 64 for a fingerprint, both stable across a replay of the same stop.
fn derived(label: &str, seed: &str) -> String {
    use sha2::{Digest as _, Sha256};
    use std::fmt::Write as _;
    let mut hasher = Sha256::new();
    hasher.update(b"soma.volume.detach:");
    hasher.update(label.as_bytes());
    hasher.update(b":");
    hasher.update(seed.as_bytes());
    let digest = hasher.finalize();
    let take = if label == "fingerprint" { 32 } else { 16 };
    let mut hex = String::with_capacity(take * 2);
    for byte in &digest[..take] {
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}
