//! Wire codec for portable extra data-volume request frames (protocol v7, tags `27..=32`).

use crate::volume::{
    DataVolumeDestroyRequest, DataVolumeSlotRequest, DataVolumeStageRequest, MAX_TENANT_BYTES,
};
use crate::{InstanceId, OperationId, RequestFingerprint, VolumeId};

use super::super::{ProtocolError, array};

/// Tag (1) + op (16) + instance (16) + volume (16) + fp (32) + slot (1) + ro (1) + size (8)
/// + `tenant_len` (2) + tenant (128).
const STAGE_FRAME_LEN: usize = 1 + 16 + 16 + 16 + 32 + 1 + 1 + 8 + 2 + MAX_TENANT_BYTES;

/// Tag (1) + op (16) + instance (16) + volume (16) + fp (32) + slot (1) + `tenant_len` (2) + tenant (128).
const SLOT_FRAME_LEN: usize = 1 + 16 + 16 + 16 + 32 + 1 + 2 + MAX_TENANT_BYTES;

/// Tag (1) + op (16) + volume (16) + fp (32) + `tenant_len` (2) + tenant (128).
const DESTROY_FRAME_LEN: usize = 1 + 16 + 16 + 32 + 2 + MAX_TENANT_BYTES;

fn encode_tenant(tenant: &str, out: &mut Vec<u8>) {
    let bytes = tenant.as_bytes();
    let taken = bytes.len().min(MAX_TENANT_BYTES);
    let mut field = [0_u8; MAX_TENANT_BYTES];
    field[..taken].copy_from_slice(&bytes[..taken]);
    out.extend_from_slice(&u16::try_from(taken).map_or([0, 0], u16::to_be_bytes));
    out.extend_from_slice(&field);
}

fn decode_tenant(bytes: &[u8]) -> Result<String, ProtocolError> {
    if bytes.len() != 2 + MAX_TENANT_BYTES {
        return Err(ProtocolError("tenant"));
    }
    let len = usize::from(u16::from_be_bytes([bytes[0], bytes[1]]));
    let field = &bytes[2..];
    if len == 0 || len > MAX_TENANT_BYTES || field[len..].iter().any(|byte| *byte != 0) {
        return Err(ProtocolError("tenant"));
    }
    std::str::from_utf8(&field[..len])
        .map(str::to_owned)
        .map_err(|_| ProtocolError("tenant"))
}

pub(super) fn encode_stage(request: &DataVolumeStageRequest, out: &mut Vec<u8>) {
    out.push(27);
    out.extend_from_slice(request.operation.as_bytes());
    out.extend_from_slice(request.instance.as_bytes());
    out.extend_from_slice(request.volume.as_bytes());
    out.extend_from_slice(request.fingerprint.as_bytes());
    out.push(request.slot);
    out.push(u8::from(request.read_only));
    out.extend_from_slice(&request.size_bytes.to_be_bytes());
    encode_tenant(&request.tenant, out);
}

pub(super) fn decode_stage(bytes: &[u8]) -> Result<DataVolumeStageRequest, ProtocolError> {
    if bytes.len() != STAGE_FRAME_LEN || bytes[82] > 1 {
        return Err(ProtocolError("data volume stage"));
    }
    Ok(DataVolumeStageRequest {
        operation: OperationId::new(array(&bytes[1..17]))
            .map_err(|_| ProtocolError("operation"))?,
        instance: InstanceId::new(array(&bytes[17..33])).map_err(|_| ProtocolError("instance"))?,
        volume: VolumeId::new(array(&bytes[33..49])).map_err(|_| ProtocolError("volume"))?,
        fingerprint: RequestFingerprint::new(array(&bytes[49..81]))
            .map_err(|_| ProtocolError("fingerprint"))?,
        slot: bytes[81],
        read_only: bytes[82] == 1,
        size_bytes: u64::from_be_bytes(array(&bytes[83..91])),
        tenant: decode_tenant(&bytes[91..])?,
    })
}

pub(super) fn encode_slot(tag: u8, request: &DataVolumeSlotRequest, out: &mut Vec<u8>) {
    out.push(tag);
    out.extend_from_slice(request.operation.as_bytes());
    out.extend_from_slice(request.instance.as_bytes());
    out.extend_from_slice(request.volume.as_bytes());
    out.extend_from_slice(request.fingerprint.as_bytes());
    out.push(request.slot);
    encode_tenant(&request.tenant, out);
}

pub(super) fn decode_slot(bytes: &[u8]) -> Result<DataVolumeSlotRequest, ProtocolError> {
    if bytes.len() != SLOT_FRAME_LEN {
        return Err(ProtocolError("data volume slot"));
    }
    Ok(DataVolumeSlotRequest {
        operation: OperationId::new(array(&bytes[1..17]))
            .map_err(|_| ProtocolError("operation"))?,
        instance: InstanceId::new(array(&bytes[17..33])).map_err(|_| ProtocolError("instance"))?,
        volume: VolumeId::new(array(&bytes[33..49])).map_err(|_| ProtocolError("volume"))?,
        fingerprint: RequestFingerprint::new(array(&bytes[49..81]))
            .map_err(|_| ProtocolError("fingerprint"))?,
        slot: bytes[81],
        tenant: decode_tenant(&bytes[82..])?,
    })
}

pub(super) fn encode_destroy(request: &DataVolumeDestroyRequest, out: &mut Vec<u8>) {
    out.push(31);
    out.extend_from_slice(request.operation.as_bytes());
    out.extend_from_slice(request.volume.as_bytes());
    out.extend_from_slice(request.fingerprint.as_bytes());
    encode_tenant(&request.tenant, out);
}

pub(super) fn decode_destroy(bytes: &[u8]) -> Result<DataVolumeDestroyRequest, ProtocolError> {
    if bytes.len() != DESTROY_FRAME_LEN {
        return Err(ProtocolError("data volume destroy"));
    }
    Ok(DataVolumeDestroyRequest {
        operation: OperationId::new(array(&bytes[1..17]))
            .map_err(|_| ProtocolError("operation"))?,
        volume: VolumeId::new(array(&bytes[17..33])).map_err(|_| ProtocolError("volume"))?,
        fingerprint: RequestFingerprint::new(array(&bytes[33..65]))
            .map_err(|_| ProtocolError("fingerprint"))?,
        tenant: decode_tenant(&bytes[65..])?,
    })
}
