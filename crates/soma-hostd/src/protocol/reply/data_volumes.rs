//! Wire codec for portable extra data-volume reply frames (protocol v7, tags `17..=20`).

use crate::VolumeId;
use crate::protocol::Reply;
use crate::volume::{EXTRA_VOLUME_SLOTS, MAX_TENANT_BYTES};

use super::volumes::MAX_VOLUME_PATH_BYTES;
use super::{ProtocolError, array};

/// Sentinel byte representing no attached extra-volume slot (`Option::None`).
const UNASSIGNED_SLOT: u8 = 0xff;

/// Tag (1) + volume (16) + slot (1) + ro (1) + size (8) + repair (1) + exit (1) + `path_len` (2) + path (256).
const STAGED_FRAME_LEN: usize = 1 + 16 + 1 + 1 + 8 + 1 + 1 + 2 + MAX_VOLUME_PATH_BYTES;

/// Tag (1) + volume (16) + slot (1) + ro (1) + size (8) + state (1).
const ATTACHED_FRAME_LEN: usize = 1 + 16 + 1 + 1 + 8 + 1;

/// Tag (1) + volume (16) + state (1) + slot (1) + ro (1) + size (8).
const INSPECTED_FRAME_LEN: usize = 1 + 16 + 1 + 1 + 1 + 8;

/// Volume (16) + slot (1) + ro (1) + size (8) + state (1) + `tenant_len` (2) + tenant (128).
const ENTRY_LEN: usize = 16 + 1 + 1 + 8 + 1 + 2 + MAX_TENANT_BYTES;

/// One attached or staged portable data volume returned by `DataVolumeListForInstance`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DataVolumeEntry {
    /// The portable data volume identity.
    pub volume: VolumeId,
    /// The extra data-volume slot (`0..4`).
    pub slot: u8,
    /// Whether this attachment is read-only.
    pub read_only: bool,
    /// Exact provisioned size in bytes.
    pub size_bytes: u64,
    /// Volume state code (`Attached` or `Staging`).
    pub state: u8,
    /// Owning tenant label.
    pub tenant: String,
}

pub(super) fn encode_data_volume(out: &mut Vec<u8>, reply: &Reply) {
    match reply {
        Reply::DataVolumeStaged {
            volume,
            slot,
            read_only,
            size_bytes,
            repair,
            exit_code,
            path,
        } => {
            out.push(17);
            out.extend_from_slice(volume.as_bytes());
            out.extend_from_slice(&[*slot, u8::from(*read_only)]);
            out.extend_from_slice(&size_bytes.to_be_bytes());
            out.extend_from_slice(&[*repair, exit_code.cast_unsigned()]);
            let bytes = path.as_bytes();
            let taken = bytes.len().min(MAX_VOLUME_PATH_BYTES);
            let mut field = [0_u8; MAX_VOLUME_PATH_BYTES];
            field[..taken].copy_from_slice(&bytes[..taken]);
            out.extend_from_slice(&u16::try_from(taken).map_or([0, 0], u16::to_be_bytes));
            out.extend_from_slice(&field);
        }
        Reply::DataVolumeAttached {
            volume,
            slot,
            read_only,
            size_bytes,
            state,
        } => {
            out.push(18);
            out.extend_from_slice(volume.as_bytes());
            out.extend_from_slice(&[*slot, u8::from(*read_only)]);
            out.extend_from_slice(&size_bytes.to_be_bytes());
            out.push(*state);
        }
        Reply::DataVolumeList { volumes } => {
            let max = usize::from(EXTRA_VOLUME_SLOTS);
            let listed = &volumes[..volumes.len().min(max)];
            let count = u8::try_from(listed.len()).unwrap_or(0);
            out.extend_from_slice(&[19, count]);
            for entry in listed {
                out.extend_from_slice(entry.volume.as_bytes());
                out.extend_from_slice(&[entry.slot, u8::from(entry.read_only)]);
                out.extend_from_slice(&entry.size_bytes.to_be_bytes());
                out.push(entry.state);
                let tenant = entry.tenant.as_bytes();
                let taken = tenant.len().min(MAX_TENANT_BYTES);
                let mut field = [0_u8; MAX_TENANT_BYTES];
                field[..taken].copy_from_slice(&tenant[..taken]);
                out.extend_from_slice(&u16::try_from(taken).map_or([0, 0], u16::to_be_bytes));
                out.extend_from_slice(&field);
            }
        }
        Reply::DataVolumeInspected {
            volume,
            state,
            slot,
            read_only,
            size_bytes,
        } => {
            out.push(20);
            out.extend_from_slice(volume.as_bytes());
            out.extend_from_slice(&[
                *state,
                slot.unwrap_or(UNASSIGNED_SLOT),
                u8::from(*read_only),
            ]);
            out.extend_from_slice(&size_bytes.to_be_bytes());
        }
        _ => {}
    }
}

pub(super) fn decode_data_volume(bytes: &[u8]) -> Result<Reply, ProtocolError> {
    let volume = |slice: &[u8]| VolumeId::new(array(slice)).map_err(|_| ProtocolError("volume"));
    match (bytes[0], bytes.len()) {
        (17, STAGED_FRAME_LEN) if bytes[18] <= 1 => {
            let length_at = STAGED_FRAME_LEN - MAX_VOLUME_PATH_BYTES - 2;
            let path_len = usize::from(u16::from_be_bytes(array(&bytes[length_at..length_at + 2])));
            let field = &bytes[STAGED_FRAME_LEN - MAX_VOLUME_PATH_BYTES..];
            if path_len == 0
                || path_len > MAX_VOLUME_PATH_BYTES
                || field[path_len..].iter().any(|byte| *byte != 0)
            {
                return Err(ProtocolError("volume path"));
            }
            Ok(Reply::DataVolumeStaged {
                volume: volume(&bytes[1..17])?,
                slot: bytes[17],
                read_only: bytes[18] == 1,
                size_bytes: u64::from_be_bytes(array(&bytes[19..27])),
                repair: bytes[27],
                exit_code: bytes[28].cast_signed(),
                path: std::str::from_utf8(&field[..path_len])
                    .map_err(|_| ProtocolError("volume path"))?
                    .to_owned(),
            })
        }
        (18, ATTACHED_FRAME_LEN) if bytes[18] <= 1 => Ok(Reply::DataVolumeAttached {
            volume: volume(&bytes[1..17])?,
            slot: bytes[17],
            read_only: bytes[18] == 1,
            size_bytes: u64::from_be_bytes(array(&bytes[19..27])),
            state: bytes[27],
        }),
        (19, len) if len >= 2 => decode_list(bytes),
        (20, INSPECTED_FRAME_LEN) if bytes[19] <= 1 => {
            let slot = match bytes[18] {
                UNASSIGNED_SLOT => None,
                s if s < EXTRA_VOLUME_SLOTS => Some(s),
                _ => return Err(ProtocolError("slot")),
            };
            Ok(Reply::DataVolumeInspected {
                volume: volume(&bytes[1..17])?,
                state: bytes[17],
                slot,
                read_only: bytes[19] == 1,
                size_bytes: u64::from_be_bytes(array(&bytes[20..28])),
            })
        }
        _ => Err(ProtocolError("reply")),
    }
}

fn decode_list(bytes: &[u8]) -> Result<Reply, ProtocolError> {
    let count = usize::from(bytes[1]);
    if count > usize::from(EXTRA_VOLUME_SLOTS) || bytes.len() != 2 + count * ENTRY_LEN {
        return Err(ProtocolError("reply"));
    }
    let mut volumes = Vec::with_capacity(count);
    for chunk in bytes[2..].as_chunks::<ENTRY_LEN>().0 {
        if chunk[17] > 1 || chunk[16] >= EXTRA_VOLUME_SLOTS {
            return Err(ProtocolError("data volume entry"));
        }
        let tenant_len = usize::from(u16::from_be_bytes([chunk[27], chunk[28]]));
        let field = &chunk[29..];
        if tenant_len == 0
            || tenant_len > MAX_TENANT_BYTES
            || field[tenant_len..].iter().any(|byte| *byte != 0)
        {
            return Err(ProtocolError("tenant"));
        }
        let tenant = std::str::from_utf8(&field[..tenant_len])
            .map(str::to_owned)
            .map_err(|_| ProtocolError("tenant"))?;
        volumes.push(DataVolumeEntry {
            volume: VolumeId::new(array(&chunk[..16])).map_err(|_| ProtocolError("volume"))?,
            slot: chunk[16],
            read_only: chunk[17] == 1,
            size_bytes: u64::from_be_bytes(array(&chunk[18..26])),
            state: chunk[26],
            tenant,
        });
    }
    Ok(Reply::DataVolumeList { volumes })
}
