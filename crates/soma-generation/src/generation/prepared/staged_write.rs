//! Writing one bundle file into staging: holes stay holes and free space keeps a reserve.

use std::{
    fs::{self, File},
    io::{self, Seek as _, SeekFrom, Write as _},
};

use sha2::{Digest as _, Sha256};

#[cfg(target_os = "linux")]
use super::PreparedPublishErrorKind;
use super::{PreparedPublishError, tree::verify_err};
use crate::generation::artifacts::Sha256Digest;

/// Most free space staging leaves to every other writer on the store's filesystem.
#[cfg(target_os = "linux")]
const MAX_RESERVE_BYTES: u64 = 1024 * 1024 * 1024;
/// Bytes written between two looks at the free space.
const SPACE_CHECK_BYTES: u64 = 64 * 1024 * 1024;

/// What a source declares about one file, and how many of its bytes are not holes.
#[derive(Clone, Copy)]
pub(super) struct FileSize {
    pub(super) logical: u64,
    pub(super) stored: u64,
}

#[cfg(unix)]
pub(super) fn stored_bytes(meta: &fs::Metadata) -> u64 {
    use std::os::unix::fs::MetadataExt as _;
    meta.blocks().saturating_mul(512).min(meta.len())
}

#[cfg(not(unix))]
pub(super) fn stored_bytes(meta: &fs::Metadata) -> u64 {
    meta.len()
}

/// Refuses a write that would leave the staging filesystem without its reserve.
///
/// A blob is compared with its name only once it is complete, so without this a mislabelled one
/// fills the store's filesystem first and starves every other writer on it. The reserve is the
/// smaller of [`MAX_RESERVE_BYTES`] and a twentieth of the filesystem.
#[cfg(target_os = "linux")]
pub(super) fn require_free_space(out: &File, bytes: u64) -> Result<(), PreparedPublishError> {
    let Ok(stat) = rustix::fs::fstatvfs(out) else {
        return Ok(());
    };
    // A filesystem that reports no blocks at all does not account for its space.
    let reserve = (stat.f_blocks.saturating_mul(stat.f_frsize) / 20).min(MAX_RESERVE_BYTES);
    if stat.f_blocks != 0
        && stat.f_bavail.saturating_mul(stat.f_frsize) < bytes.saturating_add(reserve)
    {
        return Err(PreparedPublishError::new(
            PreparedPublishErrorKind::StoreUnavailable,
            "prepared store filesystem has too little free space for this bundle",
        ));
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
#[allow(
    clippy::unnecessary_wraps,
    reason = "the Linux definition can refuse the write"
)]
pub(super) fn require_free_space(_out: &File, _bytes: u64) -> Result<(), PreparedPublishError> {
    Ok(())
}

/// Copies and hashes a file, leaving every all-zero read as a hole.
///
/// A sparse archive entry declares holes without carrying them, so writing them out would let a
/// tiny archive take as much of the disk as it cares to declare.
pub(super) fn copy_and_hash(
    reader: &mut impl io::Read,
    writer: &mut File,
    max_bytes: u64,
) -> Result<(u64, String), PreparedPublishError> {
    let mut hasher = Sha256::new();
    let mut buffer = vec![0_u8; 64 * 1024];
    let mut total = 0_u64;
    let mut unchecked = 0_u64;
    loop {
        let count = reader
            .read(&mut buffer)
            .map_err(|_| verify_err("bundle read failed"))?;
        if count == 0 {
            break;
        }
        let offset = total;
        let length = u64::try_from(count).unwrap_or(u64::MAX);
        total = total
            .checked_add(length)
            .filter(|size| *size <= max_bytes)
            .ok_or_else(|| verify_err("bundle file exceeded declared size"))?;
        hasher.update(&buffer[..count]);
        if buffer[..count].iter().all(|byte| *byte == 0) {
            continue;
        }
        unchecked = unchecked.saturating_add(length);
        if unchecked >= SPACE_CHECK_BYTES {
            require_free_space(writer, length)?;
            unchecked = 0;
        }
        writer
            .seek(SeekFrom::Start(offset))
            .and_then(|_| writer.write_all(&buffer[..count]))
            .map_err(|_| verify_err("staging write failed"))?;
    }
    // A trailing hole was never written, so the length is set explicitly.
    writer
        .set_len(total)
        .map_err(|_| verify_err("staging write failed"))?;
    let mut digest = [0_u8; 32];
    digest.copy_from_slice(hasher.finalize().as_ref());
    let hex = Sha256Digest::from_bytes(digest).to_string();
    Ok((
        total,
        hex.strip_prefix("sha256:")
            .expect("canonical hex")
            .to_owned(),
    ))
}
