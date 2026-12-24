//! What one path is, and removing it.
//!
//! Both operations look at the path itself and never follow a final symbolic link. A caller that
//! asks what a path is wants the link, not its target, because the target may not exist and the
//! two answers differ; a caller that asks to remove a link means the link.

use std::fs::{self, FileType};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::{io, thread};

use soma_guest::{EntryKind, FileOutcome};

use super::failure;
use crate::executor::rlimit::raise_nofile_limit;

/// One KiB for each of the 65,536 descriptors the agent may hold, about five times what a level
/// was measured to take. Only what a tree's depth uses of it is ever backed by memory.
const TREE_STACK: usize = 64 * 1024 * 1024;

/// Reports what the path is, or that nothing is there.
pub(super) fn status(path: &Path) -> FileOutcome {
    match fs::symlink_metadata(path) {
        Ok(metadata) => FileOutcome::Status {
            kind: Some(kind_of(metadata.file_type())),
        },
        // Absence is the answer to this question rather than a failure of it, which is why the
        // outcome carries an optional kind at all.
        Err(error) if error.raw_os_error() == Some(libc::ENOENT) => {
            FileOutcome::Status { kind: None }
        }
        Err(error) => failure::failed(&error),
    }
}

/// Reports kind, size, permission bits, and modification time of the path itself.
pub(super) fn stat(path: &Path) -> FileOutcome {
    match fs::symlink_metadata(path) {
        Ok(metadata) => FileOutcome::Stat {
            kind: kind_of(metadata.file_type()),
            size: if metadata.is_file() {
                metadata.len()
            } else {
                0
            },
            mode: metadata.mode() & 0o777,
            modified: u64::try_from(metadata.mtime()).unwrap_or(0),
        },
        Err(error) => failure::failed(&error),
    }
}

/// Moves `from` to `to`, atomically replacing a file already at `to`.
///
/// The kernel refuses a rename that would put a directory over a file or the reverse, and that
/// refusal is reported as the wrong kind rather than as a generic failure.
pub(super) fn rename(from: &Path, to: &Path) -> FileOutcome {
    failure::done(fs::rename(from, to))
}

/// Removes the path, taking a directory's contents with it only when asked.
///
/// The kind is read first so that a directory refused for being non-empty reports exactly that
/// rather than the kernel's `EISDIR` from an attempted file unlink.
///
/// The kernel follows a link whose name ends in `/` or `/.`, so the path is taken without them:
/// a recursive remove of `link/` emptied the directory the link named.
pub(super) fn remove(path: &Path, recursive: bool) -> FileOutcome {
    let path: &Path = &path.components().collect::<PathBuf>();
    let file_type = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata.file_type(),
        Err(error) => return failure::failed(&error),
    };
    let removed = if file_type.is_dir() {
        if recursive {
            remove_tree(path)
        } else {
            fs::remove_dir(path)
        }
    } else {
        fs::remove_file(path)
    };
    failure::done(removed)
}

/// Removes a directory and everything under it, on a thread with a stack for every level.
///
/// The standard library removes a tree one call deeper for each level of it, and this process is
/// PID 1: running out of its stack is a kernel panic. A level also holds one descriptor, so a tree
/// deeper than the descriptor limit is refused first, and [`TREE_STACK`] is enough for one as deep
/// as the limit this agent gives itself, here when no command has made it do so yet.
fn remove_tree(path: &Path) -> io::Result<()> {
    raise_nofile_limit();
    thread::scope(|scope| {
        thread::Builder::new()
            .stack_size(TREE_STACK)
            .spawn_scoped(scope, || fs::remove_dir_all(path))?
            .join()
            .unwrap_or_else(|_| Err(io::Error::other("the removing thread ended")))
    })
}

/// Names one entry's kind, folding everything that is neither a file nor a directory into the
/// one kind the protocol keeps for them.
pub(super) fn kind_of(file_type: FileType) -> EntryKind {
    if file_type.is_file() {
        EntryKind::File
    } else if file_type.is_dir() {
        EntryKind::Directory
    } else {
        EntryKind::Other
    }
}
