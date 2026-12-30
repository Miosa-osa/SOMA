//! Route handlers for portable extra data volumes (`VolumeKind::Data`, slots `0..=3`).

use sha2::{Digest as _, Sha256};
use soma::InstanceId;
use soma_hostd::{
    DATA_VOLUME_ALIGN_BYTES, DataVolumeDestroyRequest, DataVolumeSlotRequest,
    DataVolumeStageRequest, InstanceId as HostInstance, MAX_DATA_VOLUME_BYTES,
    MIN_DATA_VOLUME_BYTES, OperationId as HostOperation, RequestFingerprint,
    VolumeId as HostVolume,
};
use soma_local::MAX_EXTRA_VOLUMES;

use crate::{
    envelope::ApiError,
    facade::SandboxFacade,
    http::response::Response,
    owners::{Access, Resource},
    tenant::TenantId,
    volumes::{VolumeBody, VolumeFailure, VolumeOperation, VolumeReport, extra_volume_refusal},
};

use super::{scope, success};

pub(super) fn serve<F: SandboxFacade + ?Sized>(
    facade: &mut F,
    operation: VolumeOperation,
    request: &VolumeBody,
    tenant: &TenantId,
) -> Result<Response, ApiError> {
    match operation {
        VolumeOperation::Attach => attach(facade, request, tenant),
        VolumeOperation::Detach => detach(facade, request, tenant),
        VolumeOperation::Destroy => destroy(facade, request, tenant),
        VolumeOperation::Read => Err(malformed("read does not use data volume dispatch")),
    }
}

fn attach<F: SandboxFacade + ?Sized>(
    facade: &mut F,
    request: &VolumeBody,
    tenant: &TenantId,
) -> Result<Response, ApiError> {
    let slot = require_slot(request.slot)?;
    let size_bytes = request.size_bytes.unwrap_or(0);
    if size_bytes != 0 && !valid_size_bytes(size_bytes) {
        return Err(malformed(
            "size_bytes must be 0 or 4 KiB-aligned between 4 MiB and 1 TiB",
        ));
    }
    let instance_id = InstanceId::new(&request.instance_id)
        .map_err(|_| malformed("instance_id must be a valid sandbox identity"))?;
    let host_instance = HostInstance::from_hex(&request.instance_id)
        .map_err(|_| malformed("instance_id must be 32 hexadecimal characters"))?;
    let volume_id = HostVolume::from_hex(&request.volume_id)
        .map_err(|_| malformed("volume_id must be 32 hexadecimal characters"))?;
    let op = parse_or_mint_operation(&request.operation_id)?;
    let fp = parse_or_derive_fingerprint(
        &request.request_fingerprint,
        &format!(
            "attach:{}:{}:{}:{}:{}:{}:{}",
            op.hex(),
            host_instance.hex(),
            volume_id.hex(),
            slot,
            request.read_only,
            size_bytes,
            tenant.as_str()
        ),
    )?;

    scope::require(facade, Resource::Sandbox, instance_id.as_str(), tenant)?;
    require_not_other_tenant(facade, &request.volume_id, tenant)?;
    let _alone = super::volumes::changing(facade, &request.volume_id)?;
    require_not_other_tenant(facade, &request.volume_id, tenant)?;

    let stage = DataVolumeStageRequest {
        operation: op,
        instance: host_instance,
        volume: volume_id,
        fingerprint: fp,
        slot,
        read_only: request.read_only,
        size_bytes,
        tenant: tenant.as_str().to_owned(),
    };
    let attached = facade
        .attach_data_volume(&instance_id, &stage)
        .map_err(extra_volume_refusal)?;
    scope::claim(facade, Resource::Volume, &request.volume_id, tenant)?;
    let report = VolumeReport::from_data(VolumeOperation::Attach.name(), attached);
    Ok(success(200, VolumeOperation::Attach.name(), &report, None))
}

fn detach<F: SandboxFacade + ?Sized>(
    facade: &mut F,
    request: &VolumeBody,
    tenant: &TenantId,
) -> Result<Response, ApiError> {
    let slot = require_slot(request.slot)?;
    let instance_id = InstanceId::new(&request.instance_id)
        .map_err(|_| malformed("instance_id must be a valid sandbox identity"))?;
    let host_instance = HostInstance::from_hex(&request.instance_id)
        .map_err(|_| malformed("instance_id must be 32 hexadecimal characters"))?;
    let volume_id = HostVolume::from_hex(&request.volume_id)
        .map_err(|_| malformed("volume_id must be 32 hexadecimal characters"))?;
    let op = parse_or_mint_operation(&request.operation_id)?;
    let fp = parse_or_derive_fingerprint(
        &request.request_fingerprint,
        &format!(
            "detach:{}:{}:{}:{}:{}",
            op.hex(),
            host_instance.hex(),
            volume_id.hex(),
            slot,
            tenant.as_str()
        ),
    )?;

    scope::not_anothers(facade, instance_id.as_str(), tenant)?;
    require_not_other_tenant(facade, &request.volume_id, tenant)?;
    let _alone = super::volumes::changing(facade, &request.volume_id)?;
    require_not_other_tenant(facade, &request.volume_id, tenant)?;

    let slot_req = DataVolumeSlotRequest {
        operation: op,
        instance: host_instance,
        volume: volume_id,
        fingerprint: fp,
        slot,
        tenant: tenant.as_str().to_owned(),
    };
    let detached = facade
        .detach_data_volume(&instance_id, &slot_req)
        .map_err(extra_volume_refusal)?;
    let report = VolumeReport::from_data(VolumeOperation::Detach.name(), detached);
    Ok(success(200, VolumeOperation::Detach.name(), &report, None))
}

fn destroy<F: SandboxFacade + ?Sized>(
    facade: &mut F,
    request: &VolumeBody,
    tenant: &TenantId,
) -> Result<Response, ApiError> {
    let volume_id = HostVolume::from_hex(&request.volume_id)
        .map_err(|_| malformed("volume_id must be 32 hexadecimal characters"))?;
    let op = parse_or_mint_operation(&request.operation_id)?;
    let fp = parse_or_derive_fingerprint(
        &request.request_fingerprint,
        &format!(
            "destroy:{}:{}:{}",
            op.hex(),
            volume_id.hex(),
            tenant.as_str()
        ),
    )?;

    require_not_other_tenant(facade, &request.volume_id, tenant)?;
    let _alone = super::volumes::changing(facade, &request.volume_id)?;
    require_not_other_tenant(facade, &request.volume_id, tenant)?;

    let destroy_req = DataVolumeDestroyRequest {
        operation: op,
        volume: volume_id,
        fingerprint: fp,
        tenant: tenant.as_str().to_owned(),
    };
    let report = facade
        .destroy_data_volume(&destroy_req)
        .map_err(VolumeFailure::refusal)?;
    scope::release(facade, Resource::Volume, &request.volume_id);
    Ok(success(200, VolumeOperation::Destroy.name(), &report, None))
}

pub(super) fn require_not_other_tenant<F: SandboxFacade + ?Sized>(
    facade: &F,
    volume: &str,
    tenant: &TenantId,
) -> Result<(), ApiError> {
    let Some(owners) = facade.owners() else {
        return Ok(());
    };
    if owners
        .access(Resource::Volume, volume, tenant.as_str())
        .map_err(|_| scope::unavailable())?
        == Access::Other
        && !tenant.is_platform()
    {
        return Err(ApiError::new(
            403,
            "wrong_tenant",
            "the volume belongs to another tenant",
            false,
        ));
    }
    Ok(())
}

pub(super) const fn valid_size_bytes(bytes: u64) -> bool {
    bytes >= MIN_DATA_VOLUME_BYTES
        && bytes <= MAX_DATA_VOLUME_BYTES
        && bytes.is_multiple_of(DATA_VOLUME_ALIGN_BYTES)
}

fn require_slot(slot: Option<u8>) -> Result<u8, ApiError> {
    match slot {
        Some(value) if value < MAX_EXTRA_VOLUMES => Ok(value),
        _ => Err(ApiError::new(
            400,
            "invalid_volume_slot",
            "extra volume slot must be an integer between 0 and 3",
            false,
        )),
    }
}

fn parse_or_mint_operation(raw: &str) -> Result<HostOperation, ApiError> {
    if raw.is_empty() {
        let mut bytes = *uuid::Uuid::new_v4().as_bytes();
        if bytes == [0; 16] {
            bytes[15] = 1;
        }
        return HostOperation::new(bytes).map_err(|_| malformed("invalid generated operation_id"));
    }
    HostOperation::from_hex(raw)
        .map_err(|_| malformed("operation_id must be 32 hexadecimal characters"))
}

fn parse_or_derive_fingerprint(raw: &str, seed: &str) -> Result<RequestFingerprint, ApiError> {
    if raw.is_empty() {
        let digest: [u8; 32] = Sha256::digest(seed.as_bytes()).into();
        return RequestFingerprint::new(digest)
            .map_err(|_| malformed("invalid derived request_fingerprint"));
    }
    RequestFingerprint::from_hex(raw)
        .map_err(|_| malformed("request_fingerprint must be 64 hexadecimal characters"))
}

fn malformed(message: &'static str) -> ApiError {
    ApiError::new(400, "invalid_volume_request", message, false)
}
