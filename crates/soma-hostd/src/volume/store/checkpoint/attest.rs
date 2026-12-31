//! Local checkpoint volume attestation and copy-on-write `FICLONE` staging for `soma-hostd`.
//!
//! When a checkpoint was published locally on XFS or ext4, the broker records `volume.attest`
//! alongside the immutable `volume.raw`. If that record still vouches for `volume.raw`'s exact
//! kernel stamp and expected digest both before and after `FICLONE`, `soma-hostd` materializes
//! the staged workspace in O(metadata) time and records the staged file's own creation-time stamp
//! in `volume.attest` inside the private staging directory.
//!
//! Cross-host imported checkpoints, tampered files, non-XFS/non-ext4 filesystems, and
//! non-reflink fallback paths always run full cryptographic verification through
//! `sparse_copy::copy_and_verify`.

use std::{
    fs::{self, File, OpenOptions},
    io::Read as _,
    os::fd::AsFd as _,
    os::unix::fs::{MetadataExt as _, OpenOptionsExt as _},
    path::Path,
};

use soma_storage::{ReflinkOutcome, reflink_file};

use super::{BAD_SNAPSHOT, IO_FAILURE, Staging, VOLUME_FILE, sparse_copy::copy_and_verify};
use crate::VolumeError;

/// Sidecar filename matching `soma-local`'s `volume.attest` record.
pub(super) const VOLUME_ATTESTATION: &str = "volume.attest";
/// Upper bound for one attestation record line.
const MAX_RECORD_BYTES: u64 = 256;

/// Kernel identity of one regular file's bytes, matching `soma_kvm::snapshot::FileStamp`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct FileStamp {
    device: u64,
    inode: u64,
    size: u64,
    modified: (i64, i64),
    changed: (i64, i64),
}

impl FileStamp {
    pub(super) fn of(metadata: &fs::Metadata) -> Self {
        Self {
            device: metadata.dev(),
            inode: metadata.ino(),
            size: metadata.size(),
            modified: (metadata.mtime(), metadata.mtime_nsec()),
            changed: (metadata.ctime(), metadata.ctime_nsec()),
        }
    }

    pub(super) fn encode(&self) -> String {
        format!(
            "{} {} {} {} {} {} {}",
            self.device,
            self.inode,
            self.size,
            self.modified.0,
            self.modified.1,
            self.changed.0,
            self.changed.1
        )
    }

    fn decode<'a>(fields: &mut impl Iterator<Item = &'a str>) -> Option<Self> {
        let mut number = || fields.next()?.parse::<i64>().ok();
        let device = u64::try_from(number()?).ok()?;
        let inode = u64::try_from(number()?).ok()?;
        let size = u64::try_from(number()?).ok()?;
        let modified = (number()?, number()?);
        let changed = (number()?, number()?);
        Some(Self {
            device,
            inode,
            size,
            modified,
            changed,
        })
    }
}

/// Decoded `volume.attest` line compatible with `soma_kvm::snapshot::ArtifactAttestation`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct VolumeAttestation {
    digest: [u8; 32],
    stamp: FileStamp,
}

impl VolumeAttestation {
    pub(super) const fn new(digest: [u8; 32], stamp: FileStamp) -> Self {
        Self { digest, stamp }
    }

    pub(super) fn vouches(&self, current: FileStamp, size: u64, expected: &[u8; 32]) -> bool {
        self.stamp == current && self.stamp.size == size && &self.digest == expected
    }

    pub(super) fn encode(&self) -> String {
        let mut hex = String::with_capacity(64);
        for byte in self.digest {
            use std::fmt::Write as _;
            let _ = write!(&mut hex, "{byte:02x}");
        }
        format!("{hex} {}", self.stamp.encode())
    }

    pub(super) fn decode(line: &str) -> Option<Self> {
        let mut fields = line.trim_end_matches('\n').split(' ');
        let digest = parse_digest(fields.next()?)?;
        let stamp = FileStamp::decode(&mut fields)?;
        fields.next().is_none().then_some(Self { digest, stamp })
    }
}

fn parse_digest(text: &str) -> Option<[u8; 32]> {
    if text.len() != 64 || !text.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let mut bytes = [0_u8; 32];
    for (index, byte) in bytes.iter_mut().enumerate() {
        *byte = u8::from_str_radix(text.get(index * 2..index * 2 + 2)?, 16).ok()?;
    }
    Some(bytes)
}

/// Whether `file` lives on XFS or ext4, whose shared-mapping fault handlers always move `ctime`.
#[allow(unsafe_code)]
pub(super) fn stamps_hold(file: &File) -> bool {
    use std::os::fd::AsRawFd as _;
    const XFS: u64 = 0x5846_5342;
    const EXT4: u64 = 0xEF53;

    // SAFETY: `libc::statfs` is plain-old-data and `file` is a valid open descriptor.
    let mut stat: libc::statfs = unsafe { std::mem::zeroed() };
    // SAFETY: `file` is live and `stat` is writable for the duration of `fstatfs`.
    if unsafe { libc::fstatfs(file.as_raw_fd(), &raw mut stat) } != 0 {
        return false;
    }
    u64::try_from(stat.f_type).is_ok_and(|kind| matches!(kind, XFS | EXT4))
}

/// Reads a private `0600` `volume.attest` from an already-validated private archive directory.
pub(super) fn read_archive_attestation(archive_dir: &Path) -> Option<VolumeAttestation> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(archive_dir.join(VOLUME_ATTESTATION))
        .ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.mode() & 0o077 != 0 || meta.len() > MAX_RECORD_BYTES {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(MAX_RECORD_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > MAX_RECORD_BYTES {
        return None;
    }
    VolumeAttestation::decode(std::str::from_utf8(&bytes).ok()?)
}

/// Materializes `pending/volume.img` from `source`, using `FICLONE` when `archive_attest`
/// vouches for `source` on a stamp-holding filesystem and falling back to full sparse copy and
/// SHA-256 verification otherwise.
pub(super) fn stage_checkpoint_volume(
    source: &File,
    pending: &Staging,
    length: u64,
    expected: &[u8; 32],
    archive_attest: Option<VolumeAttestation>,
) -> Result<(), VolumeError> {
    let meta = source.metadata().map_err(|_| IO_FAILURE)?;
    if !meta.is_file() || meta.len() != length || meta.mode() & 0o077 != 0 {
        return Err(BAD_SNAPSHOT);
    }
    let target_path = pending.path.join(VOLUME_FILE);
    let target = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&target_path)
        .map_err(|_| IO_FAILURE)?;

    let valid_local = archive_attest.filter(|record| {
        stamps_hold(source)
            && stamps_hold(&target)
            && record.vouches(FileStamp::of(&meta), length, expected)
    });

    let cloned = if let Some(record) = valid_local {
        match reflink_file(source.as_fd(), target.as_fd()) {
            Ok(ReflinkOutcome::Cloned) => {
                let after = source.metadata().map_err(|_| IO_FAILURE)?;
                let target_len = target.metadata().map_err(|_| IO_FAILURE)?.len();
                if target_len == length && record.vouches(FileStamp::of(&after), length, expected) {
                    target.sync_all().map_err(|_| IO_FAILURE)?;
                    true
                } else {
                    let _ignored = fs::remove_file(&target_path);
                    return Err(BAD_SNAPSHOT);
                }
            }
            Ok(ReflinkOutcome::Unsupported) => false,
            Err(_) => {
                let _ignored = fs::remove_file(&target_path);
                return Err(IO_FAILURE);
            }
        }
    } else {
        false
    };

    if !cloned && let Err(error) = copy_and_verify(source, &target, length, expected) {
        let _ignored = fs::remove_file(&target_path);
        return Err(error);
    }

    if valid_local.is_some()
        && stamps_hold(&target)
        && let Ok(target_meta) = target.metadata()
    {
        let stage_att = VolumeAttestation::new(*expected, FileStamp::of(&target_meta));
        let _ignored = pending.write(
            VOLUME_ATTESTATION,
            format!("{}\n", stage_att.encode()).as_bytes(),
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests;
