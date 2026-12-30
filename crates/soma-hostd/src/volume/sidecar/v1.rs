//! Sidecar version 1 binary codec (slot-6 `VolumeKind::Workspace` volumes).

use sha2::{Digest, Sha256};

use crate::{GenerationId, InstanceId, VolumeId};

use super::{
    MAX_TENANT_BYTES, SIDECAR_LEN, SIDECAR_MAGIC, SIDECAR_VERSION, SidecarError, VolumeSidecar,
    VolumeState, array,
};

pub(super) fn encode(sidecar: &VolumeSidecar) -> Result<Vec<u8>, SidecarError> {
    if sidecar.tenant.is_empty() || sidecar.tenant.len() > MAX_TENANT_BYTES {
        return Err(SidecarError::Tenant);
    }
    if sidecar.state == VolumeState::Staging {
        return Err(SidecarError::State);
    }
    let instance = sidecar.instance.ok_or(SidecarError::Identity)?;
    let generation = sidecar.generation.ok_or(SidecarError::Identity)?;
    if sidecar.slot.is_some() {
        return Err(SidecarError::Slot);
    }
    if sidecar.read_only {
        return Err(SidecarError::Flags);
    }
    let tenant = sidecar.tenant.as_bytes();
    let tenant_len = u16::try_from(tenant.len()).map_err(|_| SidecarError::Tenant)?;
    let mut tenant_field = [0_u8; MAX_TENANT_BYTES];
    tenant_field[..tenant.len()].copy_from_slice(tenant);
    let mut out = vec![0_u8; SIDECAR_LEN];
    let mut cursor = 0;
    let mut put = |bytes: &[u8]| {
        out[cursor..cursor + bytes.len()].copy_from_slice(bytes);
        cursor += bytes.len();
    };
    put(SIDECAR_MAGIC);
    put(&SIDECAR_VERSION.to_be_bytes());
    put(&[sidecar.state.code()]);
    put(sidecar.volume.as_bytes());
    put(instance.as_bytes());
    put(generation.as_bytes());
    put(&tenant_len.to_be_bytes());
    put(&tenant_field);
    put(&sidecar.size_class_gib.to_be_bytes());
    put(&sidecar.dek_id);
    put(&sidecar.created_at_nanos.to_be_bytes());
    put(&sidecar.last_transition_nanos.to_be_bytes());
    let body_len = SIDECAR_LEN - 32;
    let checksum: [u8; 32] = Sha256::digest(&out[..body_len]).into();
    out[body_len..].copy_from_slice(&checksum);
    Ok(out)
}

pub(super) fn decode(bytes: &[u8]) -> Result<VolumeSidecar, SidecarError> {
    let mut cursor = 10;
    let mut take = |n: usize| {
        let slice = &bytes[cursor..cursor + n];
        cursor += n;
        slice
    };
    let state = VolumeState::from_code(take(1)[0])
        .filter(|state| *state != VolumeState::Staging)
        .ok_or(SidecarError::State)?;
    let volume = VolumeId::new(array(take(16))).map_err(|_| SidecarError::Identity)?;
    let instance = InstanceId::new(array(take(16))).map_err(|_| SidecarError::Identity)?;
    let generation = GenerationId::new(array(take(32))).map_err(|_| SidecarError::Identity)?;
    let tenant_len = usize::from(u16::from_be_bytes(array(take(2))));
    let tenant_field = take(MAX_TENANT_BYTES);
    if tenant_len == 0 || tenant_len > MAX_TENANT_BYTES {
        return Err(SidecarError::Tenant);
    }
    let tenant = std::str::from_utf8(&tenant_field[..tenant_len])
        .map_err(|_| SidecarError::Tenant)?
        .to_owned();
    if tenant_field[tenant_len..].iter().any(|byte| *byte != 0) {
        return Err(SidecarError::Tenant);
    }
    let size_class_gib = u32::from_be_bytes(array(take(4)));
    let dek_id = array(take(16));
    let created_at_nanos = u64::from_be_bytes(array(take(8)));
    let last_transition_nanos = u64::from_be_bytes(array(take(8)));
    Ok(VolumeSidecar::workspace(
        volume,
        instance,
        generation,
        tenant,
        size_class_gib,
        state,
        dek_id,
        created_at_nanos,
        last_transition_nanos,
    ))
}
