//! The Machine shape behind each pool key a ledger has served, one small file per key.
//!
//! A record names its pool by the digest of the key, which can be compared and not read back. A
//! daemon restarted with another shape needs the size of the Instances it keeps, so the shape of a
//! key is durable before the first worker of that key is built.

use std::{fs, io, path::Path};

use sha2::{Digest, Sha256};

use super::files;
use crate::{MachineShape, MemoryClass, PoolKeyDigest, ValidShape, WorkloadClass};

const MAGIC: &[u8; 8] = b"SOMASHAP";
const BODY_LEN: usize = 8 + 4 + 8 + 1 + 8 + 8 + 1 + 4 + 4;
const LEN: usize = BODY_LEN + 32;

/// Makes the shape of `key` durable, unless it already is.
pub(super) fn remember(root: &Path, key: PoolKeyDigest, shape: &ValidShape) -> io::Result<()> {
    let bytes = encode(shape.shape());
    let path = root.join(name(key));
    if fs::read(&path).is_ok_and(|kept| kept == bytes) {
        return Ok(());
    }
    let staged = root.join(format!("{}.{}", name(key), files::UNPUBLISHED));
    files::write_synced(&staged, &bytes)?;
    fs::rename(staged, path)?;
    files::sync_directory(root)
}

/// The shape recorded for `key`, or none when no build that records shapes served it here.
pub(super) fn of(root: &Path, key: PoolKeyDigest) -> io::Result<Option<ValidShape>> {
    match fs::read(root.join(name(key))) {
        Ok(bytes) => decode(&bytes)
            .map(Some)
            .ok_or_else(|| io::ErrorKind::InvalidData.into()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn name(key: PoolKeyDigest) -> String {
    use std::fmt::Write as _;
    let mut name = String::with_capacity(70);
    for byte in key.as_bytes() {
        let _ = write!(name, "{byte:02x}");
    }
    name + ".shape"
}

fn encode(shape: &MachineShape) -> Vec<u8> {
    let resident = match shape.memory_class {
        MemoryClass::Guaranteed => 0,
        MemoryClass::Elastic {
            expected_resident_bytes,
        } => expected_resident_bytes,
    };
    let mut out = Vec::with_capacity(LEN);
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&shape.vcpus.to_be_bytes());
    out.extend_from_slice(&shape.guest_memory_bytes.to_be_bytes());
    out.push(shape.memory_class.code());
    out.extend_from_slice(&resident.to_be_bytes());
    out.extend_from_slice(&shape.private_storage_bytes.to_be_bytes());
    out.push(shape.workload.code());
    out.extend_from_slice(&shape.network_units.to_be_bytes());
    out.extend_from_slice(&shape.descriptors.to_be_bytes());
    let checksum: [u8; 32] = Sha256::digest(&out).into();
    out.extend_from_slice(&checksum);
    out
}

fn decode(bytes: &[u8]) -> Option<ValidShape> {
    if bytes.len() != LEN || !bytes.starts_with(MAGIC) {
        return None;
    }
    let (body, checksum) = bytes.split_at(BODY_LEN);
    let expected: [u8; 32] = Sha256::digest(body).into();
    if checksum != expected {
        return None;
    }
    let long = |at: usize| Some(u64::from_be_bytes(body.get(at..at + 8)?.try_into().ok()?));
    let word = |at: usize| Some(u32::from_be_bytes(body.get(at..at + 4)?.try_into().ok()?));
    let memory_class = match body[20] {
        1 => MemoryClass::Guaranteed,
        2 => MemoryClass::Elastic {
            expected_resident_bytes: long(21)?,
        },
        _ => return None,
    };
    MachineShape {
        vcpus: word(8)?,
        guest_memory_bytes: long(12)?,
        memory_class,
        private_storage_bytes: long(29)?,
        workload: WorkloadClass::from_code(body[37])?,
        network_units: word(38)?,
        descriptors: word(42)?,
    }
    .validate()
    .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shape_reads_back_whole_and_a_damaged_one_is_refused() {
        let root = tempfile::tempdir().expect("tempdir");
        let key = PoolKeyDigest::from_bytes([7; 32]);
        assert_eq!(of(root.path(), key).expect("read"), None);
        let shape = MachineShape {
            vcpus: 3,
            guest_memory_bytes: 5 << 30,
            memory_class: MemoryClass::Elastic {
                expected_resident_bytes: 1 << 30,
            },
            private_storage_bytes: 9 << 30,
            workload: WorkloadClass::IdleInteractive,
            network_units: 2,
            descriptors: 17,
        }
        .validate()
        .expect("shape");
        remember(root.path(), key, &shape).expect("remember");
        assert_eq!(of(root.path(), key).expect("read"), Some(shape));

        let path = root.path().join(name(key));
        let mut bytes = fs::read(&path).expect("bytes");
        bytes[12] ^= 1;
        fs::write(&path, bytes).expect("damage");
        assert!(of(root.path(), key).is_err());
    }
}
