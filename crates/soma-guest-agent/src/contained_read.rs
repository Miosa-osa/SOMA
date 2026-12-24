//! Reading a whole file whose path the workload controls, without ever waiting on it.
//!
//! The agent serves every request on one thread, and opening a FIFO waits for its other end. A
//! path the workload can write to is therefore opened without blocking, must turn out to be a
//! regular file, and is read only up to a limit its caller sets.

use std::fs::{File, OpenOptions};
use std::io::{self, ErrorKind, Read as _};
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::Path;

/// Opens the regular file at `path`, following links, without waiting for anything.
///
/// # Errors
///
/// Returns the open failure, and [`ErrorKind::InvalidInput`] for anything else at the path.
pub fn open(path: &Path) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY)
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
    let mut bytes = Vec::new();
    open(path)?
        .take(limit.saturating_add(1))
        .read_to_end(&mut bytes)?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > limit {
        return Err(ErrorKind::FileTooLarge.into());
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fifo_is_refused_without_waiting_and_a_file_is_read_whole_or_not_at_all() {
        let directory = tempfile::tempdir().expect("directory");
        let fifo = directory.path().join("fifo");
        let made = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .expect("mkfifo");
        assert!(made.success());
        // A blocking open would never come back: nothing opens the other end.
        let refused = regular(&fifo, 16).expect_err("a FIFO");
        assert_eq!(refused.kind(), ErrorKind::InvalidInput);

        let file = directory.path().join("file");
        std::fs::write(&file, b"12345678").expect("file");
        assert_eq!(regular(&file, 8).expect("within the limit"), b"12345678");
        let refused = regular(&file, 7).expect_err("over the limit");
        assert_eq!(refused.kind(), ErrorKind::FileTooLarge);
    }
}
