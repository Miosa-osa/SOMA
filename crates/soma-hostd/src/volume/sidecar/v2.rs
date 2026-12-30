//! Sidecar version 2 encoding and decoding for portable extra data volumes (`VolumeKind::Data`).
//!
//! Layout (`SIDECAR_V2_LEN = 280` bytes):
//! - `[0..8]`    magic `b"SOMAVOL\0"`
//! - `[8..10]`   version `2` (big-endian `u16`)
//! - `[10]`      state (`1=Attached, 2=Detached, 3=Deleting, 4=Staging`)
//! - `[11]`      kind (`1=Data`)
//! - `[12]`      slot (`0..=3` when `Attached | Staging`, `0xff` when `Detached | Deleting`)
//! - `[13]`      flags (bit 0 = `read_only`; bits `1..7` must be zero)
//! - `[14..30]`  volume id (16 bytes, non-zero)
//! - `[30..46]`  instance id (16 bytes; all-zero when `Detached | Deleting`, non-zero otherwise)
//! - `[46..78]`  generation id (32 bytes; always all-zero for `Data` volumes)
//! - `[78..80]`  tenant length (big-endian `u16`, `1..=128`)
//! - `[80..208]` tenant UTF-8 bytes, zero-padded
//! - `[208..216]` exact provisioned `size_bytes` (big-endian `u64`, 4 KiB-aligned)
//! - `[216..232]` opaque per-volume `dek_id` (16 bytes)
//! - `[232..240]` `created_at_nanos` (big-endian `u64`)
//! - `[240..248]` `last_transition_nanos` (big-endian `u64`)
//! - `[248..280]` SHA-256 checksum over `[0..248]`

use sha2::{Digest, Sha256};

use crate::{InstanceId, VolumeId};

use super::{
    DATA_VOLUME_ALIGN_BYTES, EXTRA_VOLUME_SLOTS, MAX_DATA_VOLUME_BYTES, MAX_TENANT_BYTES,
    MIN_DATA_VOLUME_BYTES, SIDECAR_MAGIC, SIDECAR_VERSION_DATA, SidecarError, VolumeKind,
    VolumeSidecar, VolumeState, array,
};

/// Sentinel byte meaning no extra volume slot is currently bound.
pub const UNASSIGNED_SLOT: u8 = 0xff;

/// Exact encoded size of one Sidecar v2 record.
pub const SIDECAR_V2_LEN: usize =
    8 + 2 + 1 + 1 + 1 + 1 + 16 + 16 + 32 + 2 + MAX_TENANT_BYTES + 8 + 16 + 8 + 8 + 32;

/// Validates that `size_bytes` is a valid byte size for a `Data` volume.
#[must_use]
pub const fn valid_data_size(size_bytes: u64) -> bool {
    size_bytes >= MIN_DATA_VOLUME_BYTES
        && size_bytes <= MAX_DATA_VOLUME_BYTES
        && size_bytes.is_multiple_of(DATA_VOLUME_ALIGN_BYTES)
}

/// Encodes one `VolumeKind::Data` sidecar in version 2 layout.
pub(super) fn encode(sidecar: &VolumeSidecar) -> Result<Vec<u8>, SidecarError> {
    if sidecar.kind != VolumeKind::Data {
        return Err(SidecarError::Kind);
    }
    if sidecar.tenant.is_empty() || sidecar.tenant.len() > MAX_TENANT_BYTES {
        return Err(SidecarError::Tenant);
    }
    if sidecar.generation.is_some() {
        return Err(SidecarError::Identity);
    }
    if !valid_data_size(sidecar.size_bytes) {
        return Err(SidecarError::Size);
    }
    let (instance_bytes, slot_byte) = match sidecar.state {
        VolumeState::Attached | VolumeState::Staging => {
            let instance = sidecar.instance.ok_or(SidecarError::Identity)?;
            let slot = sidecar
                .slot
                .filter(|&slot| slot < EXTRA_VOLUME_SLOTS)
                .ok_or(SidecarError::Slot)?;
            (*instance.as_bytes(), slot)
        }
        VolumeState::Detached | VolumeState::Deleting => {
            if sidecar.instance.is_some() {
                return Err(SidecarError::Identity);
            }
            if sidecar.slot.is_some() {
                return Err(SidecarError::Slot);
            }
            if sidecar.read_only {
                return Err(SidecarError::Flags);
            }
            ([0_u8; 16], UNASSIGNED_SLOT)
        }
    };
    let tenant = sidecar.tenant.as_bytes();
    let tenant_len = u16::try_from(tenant.len()).map_err(|_| SidecarError::Tenant)?;
    let mut tenant_field = [0_u8; MAX_TENANT_BYTES];
    tenant_field[..tenant.len()].copy_from_slice(tenant);

    let mut out = vec![0_u8; SIDECAR_V2_LEN];
    let mut cursor = 0;
    let mut put = |bytes: &[u8]| {
        out[cursor..cursor + bytes.len()].copy_from_slice(bytes);
        cursor += bytes.len();
    };
    put(SIDECAR_MAGIC);
    put(&SIDECAR_VERSION_DATA.to_be_bytes());
    put(&[
        sidecar.state.code(),
        sidecar.kind.code(),
        slot_byte,
        u8::from(sidecar.read_only),
    ]);
    put(sidecar.volume.as_bytes());
    put(&instance_bytes);
    put(&[0_u8; 32]);
    put(&tenant_len.to_be_bytes());
    put(&tenant_field);
    put(&sidecar.size_bytes.to_be_bytes());
    put(&sidecar.dek_id);
    put(&sidecar.created_at_nanos.to_be_bytes());
    put(&sidecar.last_transition_nanos.to_be_bytes());
    let body_len = SIDECAR_V2_LEN - 32;
    let checksum: [u8; 32] = Sha256::digest(&out[..body_len]).into();
    out[body_len..].copy_from_slice(&checksum);
    Ok(out)
}

/// Decodes one version 2 sidecar after magic, length, checksum, and version have been verified.
pub(super) fn decode(bytes: &[u8]) -> Result<VolumeSidecar, SidecarError> {
    let mut cursor = 10;
    let mut take = |n: usize| {
        let slice = &bytes[cursor..cursor + n];
        cursor += n;
        slice
    };
    let state = VolumeState::from_code(take(1)[0]).ok_or(SidecarError::State)?;
    let kind = VolumeKind::from_code(take(1)[0]).ok_or(SidecarError::Kind)?;
    if kind != VolumeKind::Data {
        return Err(SidecarError::Kind);
    }
    let slot_byte = take(1)[0];
    let flags = take(1)[0];
    if flags & !1 != 0 {
        return Err(SidecarError::Flags);
    }
    let read_only = flags & 1 != 0;
    let volume = VolumeId::new(array(take(16))).map_err(|_| SidecarError::Identity)?;
    let instance_raw: [u8; 16] = array(take(16));
    let generation_raw: [u8; 32] = array(take(32));
    if generation_raw.iter().any(|byte| *byte != 0) {
        return Err(SidecarError::Identity);
    }
    let (instance, slot) = match state {
        VolumeState::Attached | VolumeState::Staging => {
            let instance = InstanceId::new(instance_raw).map_err(|_| SidecarError::Identity)?;
            if slot_byte >= EXTRA_VOLUME_SLOTS {
                return Err(SidecarError::Slot);
            }
            (Some(instance), Some(slot_byte))
        }
        VolumeState::Detached | VolumeState::Deleting => {
            if instance_raw.iter().any(|byte| *byte != 0) {
                return Err(SidecarError::Identity);
            }
            if slot_byte != UNASSIGNED_SLOT {
                return Err(SidecarError::Slot);
            }
            if read_only {
                return Err(SidecarError::Flags);
            }
            (None, None)
        }
    };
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
    let size_bytes = u64::from_be_bytes(array(take(8)));
    if !valid_data_size(size_bytes) {
        return Err(SidecarError::Size);
    }
    let dek_id = array(take(16));
    let created_at_nanos = u64::from_be_bytes(array(take(8)));
    let last_transition_nanos = u64::from_be_bytes(array(take(8)));
    Ok(VolumeSidecar {
        kind: VolumeKind::Data,
        volume,
        instance,
        generation: None,
        tenant,
        size_class_gib: u32::try_from(size_bytes.div_ceil(1 << 30)).unwrap_or(u32::MAX),
        size_bytes,
        slot,
        read_only,
        state,
        dek_id,
        created_at_nanos,
        last_transition_nanos,
    })
}
