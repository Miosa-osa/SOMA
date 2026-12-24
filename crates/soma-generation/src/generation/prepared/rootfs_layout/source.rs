//! Opening the caller's rootfs archive once, so every check and every hash is of one file.

use std::{
    fs::{File, OpenOptions},
    io,
    path::Path,
};

use super::{MAX_ROOTFS_ARCHIVE_BYTES, compile_err};
use crate::generation::prepared::{
    PreparedPublishError, PreparedPublishErrorKind, tree::verify_err,
};

/// Opens the archive without following a symbolic link at its last component, and refuses
/// anything but a regular, non-empty file within the size bound.
///
/// The checks are made on the open file and not on the path, and the caller hashes from the
/// handle returned, so replacing the path afterwards changes nothing that is read.
pub(super) fn open_archive(rootfs_tar: &Path) -> Result<File, PreparedPublishError> {
    let file = open_without_following(rootfs_tar)?;
    let meta = file
        .metadata()
        .map_err(|_| invalid("rootfs tar archive does not exist or cannot be described"))?;
    if !meta.is_file() {
        return Err(invalid("rootfs tar path is not a regular file"));
    }
    if meta.len() == 0 || meta.len() > MAX_ROOTFS_ARCHIVE_BYTES {
        return Err(invalid(
            "rootfs tar archive is empty or exceeds the supported size bound",
        ));
    }
    Ok(file)
}

#[cfg(unix)]
fn open_without_following(rootfs_tar: &Path) -> Result<File, PreparedPublishError> {
    use std::os::unix::fs::OpenOptionsExt as _;

    // Without `O_NONBLOCK` a FIFO at the path would hold the open until somebody writes to it.
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(rootfs_tar)
        .map_err(|error| refusal(&error, error.raw_os_error() == Some(libc::ELOOP)))
}

/// This platform has no open that refuses a link, so the link check and the open are two steps.
#[cfg(not(unix))]
fn open_without_following(rootfs_tar: &Path) -> Result<File, PreparedPublishError> {
    let linked = std::fs::symlink_metadata(rootfs_tar)
        .map_err(|error| refusal(&error, false))?
        .file_type()
        .is_symlink();
    if linked {
        return Err(verify_err("rootfs tar path must not be a symbolic link"));
    }
    OpenOptions::new()
        .read(true)
        .open(rootfs_tar)
        .map_err(|error| refusal(&error, false))
}

fn refusal(error: &io::Error, linked: bool) -> PreparedPublishError {
    if linked {
        verify_err("rootfs tar path must not be a symbolic link")
    } else if error.kind() == io::ErrorKind::NotFound {
        invalid("rootfs tar archive does not exist or cannot be described")
    } else {
        compile_err("failed to open rootfs tar")
    }
}

fn invalid(detail: &str) -> PreparedPublishError {
    PreparedPublishError::new(PreparedPublishErrorKind::InvalidSource, detail)
}
