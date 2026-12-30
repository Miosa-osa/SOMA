//! Validation, attachment, and rollback of `extra_volumes` declared on `POST /v1/sandboxes`.

use sha2::{Digest as _, Sha256};
use soma::{DestroyMachineRequest, InstanceId, OperationId};
use soma_hostd::{
    DataVolumeSlotRequest, DataVolumeStageRequest, InstanceId as HostInstance,
    OperationId as HostOperation, RequestFingerprint, VolumeId as HostVolume,
};
use soma_local::MAX_EXTRA_VOLUMES;

use crate::{
    envelope::ApiError, facade::SandboxFacade, owners::Resource, report::ExtraVolumeReady,
    tenant::TenantId, volumes::extra_volume_refusal, wire::ExtraVolumeSpec,
};

use super::super::{data_volumes, scope, volumes};

/// Validates all create-time `extra_volumes` before any sandbox is launched.
pub(super) fn validate_specs<F: SandboxFacade + ?Sized>(
    facade: &F,
    specs: &[ExtraVolumeSpec],
    tenant: &TenantId,
) -> Result<(), ApiError> {
    if specs.len() > usize::from(MAX_EXTRA_VOLUMES) {
        return Err(ApiError::new(
            400,
            "invalid_volume_slot",
            "at most 4 extra volumes may be attached to one sandbox",
            false,
        ));
    }
    let mut seen_slots = 0_u8;
    let mut seen_volumes = Vec::with_capacity(specs.len());
    for spec in specs {
        if spec.slot >= MAX_EXTRA_VOLUMES {
            return Err(ApiError::new(
                400,
                "invalid_volume_slot",
                "extra volume slot must be an integer between 0 and 3",
                false,
            ));
        }
        let bit = 1_u8 << spec.slot;
        if seen_slots & bit != 0 {
            return Err(ApiError::new(
                400,
                "invalid_volume_slot",
                "duplicate slot in extra_volumes",
                false,
            ));
        }
        seen_slots |= bit;
        let volume_id = HostVolume::from_hex(&spec.volume_id).map_err(|_| {
            ApiError::new(
                400,
                "invalid_volume_request",
                "extra volume_id must be 32 hexadecimal characters",
                false,
            )
        })?;
        if seen_volumes.contains(&volume_id) {
            return Err(ApiError::new(
                400,
                "invalid_volume_request",
                "duplicate volume_id in extra_volumes",
                false,
            ));
        }
        seen_volumes.push(volume_id);
        if spec.size_bytes != 0 && !data_volumes::valid_size_bytes(spec.size_bytes) {
            return Err(ApiError::new(
                400,
                "invalid_volume_request",
                "size_bytes must be 0 or 4 KiB-aligned between 4 MiB and 1 TiB",
                false,
            ));
        }
        data_volumes::require_not_other_tenant(facade, &spec.volume_id, tenant)?;
    }
    Ok(())
}

/// Attaches every requested extra volume to the newly launched sandbox, rolling back every
/// previously attached volume AND destroying the sandbox if any attach fails.
pub(super) fn attach_all_or_rollback<F: SandboxFacade + ?Sized>(
    facade: &mut F,
    instance_id: &InstanceId,
    launch_op: &OperationId,
    specs: &[ExtraVolumeSpec],
    tenant: &TenantId,
) -> Result<Vec<ExtraVolumeReady>, ApiError> {
    if specs.is_empty() {
        return Ok(Vec::new());
    }
    let host_instance = HostInstance::from_hex(instance_id.as_str()).map_err(|_| {
        ApiError::new(
            400,
            "invalid_volume_request",
            "instance_id must be 32 hexadecimal characters for extra_volumes",
            false,
        )
    })?;
    let mut attached: Vec<(ExtraVolumeReady, HostVolume)> = Vec::with_capacity(specs.len());
    for spec in specs {
        let result = attach_one(facade, instance_id, host_instance, launch_op, spec, tenant);
        match result {
            Ok((ready, host_vol)) => attached.push((ready, host_vol)),
            Err(error) => {
                rollback(
                    facade,
                    instance_id,
                    host_instance,
                    launch_op,
                    &attached,
                    tenant,
                );
                return Err(error);
            }
        }
    }
    Ok(attached.into_iter().map(|(ready, _)| ready).collect())
}

fn attach_one<F: SandboxFacade + ?Sized>(
    facade: &mut F,
    instance_id: &InstanceId,
    host_instance: HostInstance,
    launch_op: &OperationId,
    spec: &ExtraVolumeSpec,
    tenant: &TenantId,
) -> Result<(ExtraVolumeReady, HostVolume), ApiError> {
    let volume = HostVolume::from_hex(&spec.volume_id).map_err(|_| {
        ApiError::new(
            400,
            "invalid_volume_request",
            "extra volume_id must be 32 hexadecimal characters",
            false,
        )
    })?;
    let _alone = volumes::changing(facade, &spec.volume_id)?;
    data_volumes::require_not_other_tenant(facade, &spec.volume_id, tenant)?;
    let seed = format!(
        "create-attach:{}:{}:{}:{}",
        launch_op.as_str(),
        host_instance.hex(),
        volume.hex(),
        spec.slot
    );
    let stage = DataVolumeStageRequest {
        operation: derived_operation(&seed),
        instance: host_instance,
        volume,
        fingerprint: derived_fingerprint(&seed),
        slot: spec.slot,
        read_only: spec.read_only,
        size_bytes: spec.size_bytes,
        tenant: tenant.as_str().to_owned(),
    };
    let success = facade
        .attach_data_volume(instance_id, &stage)
        .map_err(extra_volume_refusal)?;
    scope::claim(facade, Resource::Volume, &spec.volume_id, tenant)?;
    let ready = ExtraVolumeReady {
        volume_id: success.volume_id,
        slot: success.slot,
        device: success.device,
        mount_point: success.mount_point,
        read_only: success.read_only,
        size_bytes: success.size_bytes,
        state: success.state,
    };
    Ok((ready, volume))
}

fn rollback<F: SandboxFacade + ?Sized>(
    facade: &mut F,
    instance_id: &InstanceId,
    host_instance: HostInstance,
    launch_op: &OperationId,
    attached: &[(ExtraVolumeReady, HostVolume)],
    tenant: &TenantId,
) {
    for (ready, volume) in attached.iter().rev() {
        let seed = format!(
            "create-rollback:{}:{}:{}:{}",
            launch_op.as_str(),
            host_instance.hex(),
            volume.hex(),
            ready.slot
        );
        let detach = DataVolumeSlotRequest {
            operation: derived_operation(&seed),
            instance: host_instance,
            volume: *volume,
            fingerprint: derived_fingerprint(&seed),
            slot: ready.slot,
            tenant: tenant.as_str().to_owned(),
        };
        let _ = facade.detach_data_volume(instance_id, &detach);
    }
    if let Ok(op) = OperationId::new(uuid::Uuid::new_v4().simple().to_string()) {
        let _ = facade.destroy(DestroyMachineRequest::new(op, instance_id.clone()));
    }
    crate::egress::forget(instance_id);
}

fn derived_operation(seed: &str) -> HostOperation {
    let digest: [u8; 32] = Sha256::digest(format!("op:{seed}").as_bytes()).into();
    let mut bytes = [0_u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    if bytes == [0; 16] {
        bytes[15] = 1;
    }
    HostOperation::new(bytes).expect("nonzero")
}

fn derived_fingerprint(seed: &str) -> RequestFingerprint {
    let mut digest: [u8; 32] = Sha256::digest(format!("fp:{seed}").as_bytes()).into();
    if digest == [0; 32] {
        digest[31] = 1;
    }
    RequestFingerprint::new(digest).expect("nonzero")
}
