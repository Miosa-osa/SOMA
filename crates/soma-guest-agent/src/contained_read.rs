//! Reading or replacing a whole file at a path the workload controls, without waiting on what
//! the workload put there.
//!
//! The agent serves every request on one thread, and opening a FIFO waits for its other end. A
//! path the workload can write to is therefore opened without blocking, must turn out to be a
//! regular file, and is read only up to a limit its caller sets. A path the agent writes is opened
//! the same way but without following a link, and a new file takes the place of anything else.
//!
//! What stays unbounded is the file system itself. When a guest process serves the one the path
//! lies on (FUSE), every open, read and rename there waits for that process, and no open flag
//! changes that; the agent then serves nothing until it answers. Only the guest that mounted
//! it is held.

use std::fs::{self, File, OpenOptions, Permissions};
use std::io::{self, ErrorKind, Read as _, Write as _};
use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
use std::path::Path;

/// Opens the regular file at `path`, following links, without waiting for another
/// process to open it.
///
/// # Errors
///
/// Returns the open failure, and [`ErrorKind::InvalidInput`] for anything else at the path.
pub fn open(path: &Path) -> io::Result<File> {
    open_with(path, 0)
}

fn open_with(path: &Path, flags: libc::c_int) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY | flags)
        .open(path)?;
    // Asked of the descriptor, so what was checked is what is read.
    if file.metadata()?.is_file() {
        Ok(file)
    } else {
        Err(ErrorKind::InvalidInput.into())
    }
}

/// Reads the regular file at `path`, following links, when it holds at most `limit` bytes.
///
/// # Errors
///
/// Returns the failures of [`open`], the read failure, and [`ErrorKind::FileTooLarge`] for a
/// longer file: one cut short could name an account or a process its author did not write.
pub fn regular(path: &Path, limit: u64) -> io::Result<Vec<u8>> {
    whole(open(path)?, limit)
}

/// Reads what [`replace`] would write over: as [`regular`], but a link at `path` is refused.
///
/// # Errors
///
/// Returns the failures of [`regular`], and the open failure for a link.
pub fn regular_unlinked(path: &Path, limit: u64) -> io::Result<Vec<u8>> {
    whole(open_with(path, libc::O_NOFOLLOW)?, limit)
}

fn whole(file: File, limit: u64) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    file.take(limit.saturating_add(1)).read_to_end(&mut bytes)?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > limit {
        return Err(ErrorKind::FileTooLarge.into());
    }
    Ok(bytes)
}

/// Makes `path` a regular file holding `bytes`, whatever is there unless a directory.
///
/// A regular file is written where it is and keeps its owner and mode. A workload may have filled
/// the disk, and the bytes go over the old ones before the rest is cut off, so a file that fits
/// the blocks it already has needs no free one. Whoever mounted the file elsewhere, or another
/// file over it, sees the new bytes too.
///
/// Anything else is replaced by a new file of `mode`, written beside `path` under a name of its
/// own and renamed over it, so a FIFO is never waited for and a link is not followed. Whatever
/// was left at the name beside it is removed first.
///
/// # Errors
///
/// Returns the first failure, which includes a directory at `path` and a mount point there that
/// is no writable regular file.
pub fn replace(path: &Path, bytes: &[u8], mode: u32) -> io::Result<()> {
    if let Some(mut file) = existing(path) {
        file.write_all(bytes)?;
        return file.set_len(u64::try_from(bytes.len()).map_err(|_| ErrorKind::FileTooLarge)?);
    }
    let name = path.file_name().ok_or(ErrorKind::InvalidInput)?;
    let staging = path.with_file_name(format!(".{}.soma", name.to_string_lossy()));
    match fs::remove_file(&staging) {
        Err(error) if error.kind() != ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    // `create_new` opens nothing that is already there, link or FIFO.
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&staging)?;
    file.write_all(bytes)?;
    file.set_permissions(Permissions::from_mode(mode))?;
    fs::rename(&staging, path)
}

/// Opens the regular file at `path` for writing, or `None` when nothing there can be written so.
fn existing(path: &Path) -> Option<File> {
    let file = OpenOptions::new()
        .write(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW | libc::O_NOCTTY)
        .open(path)
        .ok()?;
    // A FIFO that something reads from opens as well.
    file.metadata().ok()?.is_file().then_some(file)
}

/// Makes a FIFO at `path` for a test, which a blocking open would never come back from.
#[cfg(test)]
pub fn fifo(path: &Path) {
    let made = std::process::Command::new("mkfifo").arg(path).status();
    assert!(made.expect("mkfifo").success());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fifo_is_refused_without_waiting_and_a_file_is_read_whole_or_not_at_all() {
        let directory = tempfile::tempdir().expect("directory");
        let fifo = directory.path().join("fifo");
        super::fifo(&fifo);
        let refused = regular(&fifo, 16).expect_err("a FIFO");
        assert_eq!(refused.kind(), ErrorKind::InvalidInput);

        let file = directory.path().join("file");
        std::fs::write(&file, b"12345678").expect("file");
        assert_eq!(regular(&file, 8).expect("within the limit"), b"12345678");
        let refused = regular(&file, 7).expect_err("over the limit");
        assert_eq!(refused.kind(), ErrorKind::FileTooLarge);
    }

    #[test]
    fn a_replacement_follows_no_link_and_opens_nothing_that_is_beside_it() {
        let directory = tempfile::tempdir().expect("directory");
        let path = directory.path().join("name");
        fifo(&directory.path().join(".name.soma"));
        let target = directory.path().join("target");
        fs::write(&target, b"kept").expect("target");
        std::os::unix::fs::symlink(&target, &path).expect("link");

        replace(&path, b"new", 0o444).expect("replaced");

        let metadata = fs::symlink_metadata(&path).expect("the new file");
        assert!(metadata.is_file());
        assert_eq!(metadata.permissions().mode() & 0o7777, 0o444);
        assert_eq!(fs::read(&path).expect("read"), b"new");
        assert_eq!(fs::read(&target).expect("read"), b"kept");
        assert!(!directory.path().join(".name.soma").exists());
    }
}
