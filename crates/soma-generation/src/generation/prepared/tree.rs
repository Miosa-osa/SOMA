//! Symlink-refusing directory inspection, bounded file reads, private writes, and sync helpers.

use std::{
    fs::{self, File, OpenOptions},
    io::{Read as _, Write as _},
    path::Path,
};

use super::{PreparedPublishError, PreparedPublishErrorKind};

/// Exact bound for `generation.id` (`sha256:` plus 64 lowercase hexadecimal digits).
pub(super) const GENERATION_ID_MAX_BYTES: u64 = 72;
/// Maximum file entries accepted from one staged bundle tree or archive.
pub(super) const MAX_BUNDLE_ENTRIES: usize = 4_096;

/// Verifies `path` is an existing non-symlink directory.
pub(super) fn require_real_dir(
    path: &Path,
    label: &str,
) -> Result<fs::Metadata, PreparedPublishError> {
    let metadata = fs::symlink_metadata(path).map_err(|_| {
        PreparedPublishError::new(
            PreparedPublishErrorKind::StoreUnavailable,
            format!("{label} does not exist or cannot be described"),
        )
    })?;
    if metadata.file_type().is_symlink() {
        return Err(verify_err(&format!("{label} is a symbolic link")));
    }
    if !metadata.is_dir() {
        return Err(PreparedPublishError::new(
            PreparedPublishErrorKind::StoreUnavailable,
            format!("{label} is not a directory"),
        ));
    }
    Ok(metadata)
}

/// Refuses any symbolic link, special file, or multi-linked file beneath `root`, optionally
/// synchronizing every file and directory.
pub(super) fn validate_tree_no_links(root: &Path, sync: bool) -> Result<(), PreparedPublishError> {
    let mut stack = vec![root.to_path_buf()];
    let mut seen = 0_usize;
    while let Some(dir) = stack.pop() {
        let meta =
            fs::symlink_metadata(&dir).map_err(|_| verify_err("directory cannot be described"))?;
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err(verify_err(
                "staged tree contains a symbolic link or non-directory",
            ));
        }
        let entries = fs::read_dir(&dir).map_err(|_| verify_err("directory cannot be read"))?;
        for entry in entries {
            let child = entry
                .map_err(|_| verify_err("directory entry cannot be read"))?
                .path();
            seen = seen
                .checked_add(1)
                .ok_or_else(|| verify_err("staged tree entry count overflow"))?;
            if seen > MAX_BUNDLE_ENTRIES {
                return Err(verify_err("staged tree exceeds maximum entry count"));
            }
            let child_meta = fs::symlink_metadata(&child)
                .map_err(|_| verify_err("staged entry cannot be described"))?;
            if child_meta.file_type().is_symlink() {
                return Err(verify_err("staged tree contains a symbolic link"));
            }
            if child_meta.is_dir() {
                stack.push(child);
                continue;
            }
            if !child_meta.is_file() {
                return Err(verify_err("staged tree contains a non-regular file"));
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt as _;
                if child_meta.nlink() != 1 {
                    return Err(verify_err("staged tree contains a hard-linked file"));
                }
            }
            if sync {
                File::open(&child)
                    .and_then(|file| file.sync_all())
                    .map_err(|_| verify_err("staged file could not be synchronized"))?;
            }
        }
        if sync {
            sync_directory(&dir)?;
        }
    }
    Ok(())
}

/// Reads at most `limit` bytes from a non-symlink regular file.
pub(super) fn read_bounded_file(path: &Path, limit: u64) -> Result<Vec<u8>, PreparedPublishError> {
    let meta =
        fs::symlink_metadata(path).map_err(|_| verify_err("required bundle file is missing"))?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(verify_err(
            "bundle file is a symbolic link or not a regular file",
        ));
    }
    if meta.len() > limit {
        return Err(verify_err("bundle file exceeds its allowed size bound"));
    }
    let mut bytes = Vec::new();
    File::open(path)
        .and_then(|file| file.take(limit + 1).read_to_end(&mut bytes))
        .map_err(|_| verify_err("bundle file could not be read"))?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > limit {
        return Err(verify_err("bundle file exceeded its allowed size bound"));
    }
    Ok(bytes)
}

/// Writes private bytes cleanly with `create_new` and `sync_all`.
pub(super) fn write_private_file(path: &Path, bytes: &[u8]) -> Result<(), PreparedPublishError> {
    let _ = fs::remove_file(path);
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let mut file = options
        .open(path)
        .map_err(|_| verify_err("staged file write failed"))?;
    file.write_all(bytes)
        .map_err(|_| verify_err("staged file write failed"))?;
    file.sync_all()
        .map_err(|_| verify_err("staged file sync failed"))
}

/// Synchronizes directory entries to disk on platforms that support directory fsync.
pub(super) fn sync_directory(path: &Path) -> Result<(), PreparedPublishError> {
    #[cfg(not(windows))]
    {
        File::open(path)
            .and_then(|dir| dir.sync_all())
            .map_err(|_| verify_err("directory synchronization failed"))
    }
    #[cfg(windows)]
    {
        fs::metadata(path)
            .map(|_| ())
            .map_err(|_| verify_err("directory verification failed"))
    }
}

pub(super) fn verify_err(detail: &str) -> PreparedPublishError {
    PreparedPublishError::new(PreparedPublishErrorKind::VerificationFailed, detail)
}
