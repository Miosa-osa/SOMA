//! Reading and writing one bounded run of bytes.
//!
//! One record carries a bounded body, so neither operation moves a whole file. Each names an
//! explicit offset, and a caller moves a large file by issuing several requests. That is why a
//! read reports whether it reached the end: it is the only way the caller knows to stop asking.

use std::cell::RefCell;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};

use soma_guest::{FileFailure, FileOutcome, MAX_CHUNK_BYTES};

use super::failure;

/// Flags every open here carries, so that no kind of file a workload puts at a path holds the agent.
///
/// A file system a guest process serves still can: see [`crate::contained_read`].
///
/// Opening a FIFO blocks until a peer opens the other end, and the agent serves every request
/// on its one thread, so a workload that put a FIFO where a file is read from would park the
/// whole Instance in `open`. `O_NONBLOCK` makes that open return at once, and it changes
/// nothing about reading or writing the regular files these operations go on to accept.
/// `O_NOCTTY` keeps a terminal device at the path from becoming the agent's controlling terminal.
const OPEN_FLAGS: libc::c_int = libc::O_NONBLOCK | libc::O_NOCTTY;

#[derive(Clone, Copy, Eq, PartialEq)]
enum Access {
    Read,
    Write,
}

/// One open regular-file descriptor kept across consecutive chunked read or write requests.
struct CachedFile {
    path: PathBuf,
    access: Access,
    file: File,
    /// File length seen when opened for reading (unused for writes).
    size: u64,
    /// Current kernel offset of `file`, used to skip redundant `lseek` calls on sequential chunks.
    cursor: u64,
}

thread_local! {
    static OPEN_FILE: RefCell<Option<CachedFile>> = const { RefCell::new(None) };
}

/// Closes any cached file descriptor immediately.
pub(super) fn invalidate_cache() {
    OPEN_FILE.with(|slot| {
        slot.borrow_mut().take();
    });
}

fn take_cached(path: &Path, access: Access) -> Option<CachedFile> {
    OPEN_FILE.with(|slot| {
        let entry = slot.borrow_mut().take()?;
        (entry.path == path && entry.access == access).then_some(entry)
    })
}

fn store_cached(entry: CachedFile) {
    OPEN_FILE.with(|slot| {
        *slot.borrow_mut() = Some(entry);
    });
}

/// Reads at most `length` bytes from `offset`, never more than one record can carry.
///
/// A request built inside the guest could ask for more than the outcome can encode, so the
/// length is capped rather than refused: a short read is already part of this contract, and the
/// caller learns the file has not ended and asks again.
///
/// The end is what the read itself found, not what the size said beforehand. A file in `/sys`
/// reports a page and holds a line, one in `/proc` reports nothing and holds any amount, and a
/// workload can shorten a file between the two calls; in each case a size-derived flag either
/// cut the file short or promised bytes that never came, which the host treats as a broken peer.
pub(super) fn read(path: &Path, offset: u64, length: u32) -> FileOutcome {
    let (mut file, mut size, cursor, from_cache) = if offset > 0
        && let Some(cached) = take_cached(path, Access::Read)
    {
        (cached.file, cached.size, cached.cursor, true)
    } else {
        invalidate_cache();
        match regular(OpenOptions::new().read(true), path) {
            Ok((file, size)) => (file, size, 0, false),
            Err(outcome) => return outcome,
        }
    };
    if offset != cursor
        && let Err(error) = file.seek(SeekFrom::Start(offset))
    {
        return failure::failed(&error);
    }
    let wanted = usize::try_from(length)
        .unwrap_or(usize::MAX)
        .min(MAX_CHUNK_BYTES);
    let mut bytes = vec![0_u8; wanted];
    let filled = match fill(&mut file, &mut bytes) {
        Ok(filled) => filled,
        Err(error) => return failure::failed(&error),
    };
    bytes.resize(filled, 0);
    let reached = offset.saturating_add(u64::try_from(filled).unwrap_or(u64::MAX));
    if from_cache
        && filled == wanted
        && (size > 0 || wanted == 0)
        && reached >= size
        && let Ok(metadata) = file.metadata()
    {
        size = metadata.len();
    }
    // `fill` stops short only when a read returned nothing, which is the end itself. A read that
    // filled the buffer exactly cannot tell, so a size that is really reported settles it and
    // saves the caller one empty round trip; a file that reports none is simply asked again.
    let end = filled < wanted || ((size > 0 || wanted == 0) && reached >= size);
    if !end && size > 0 {
        store_cached(CachedFile {
            path: path.to_path_buf(),
            access: Access::Read,
            file,
            size,
            cursor: reached,
        });
    }
    FileOutcome::Read {
        bytes: bytes.into_boxed_slice(),
        end,
    }
}

/// Writes `bytes` at `offset`, and ends the file there when the request asks it to.
///
/// Shortening is part of the same request rather than a separate one because a caller replacing
/// a file writes its last chunk and its new length together; splitting them would leave the old
/// tail visible between the two.
pub(super) fn write(
    path: &Path,
    offset: u64,
    create: bool,
    shorten: bool,
    bytes: &[u8],
) -> FileOutcome {
    let (mut file, cursor) = if !create
        && !bytes.is_empty()
        && offset > 0
        && let Some(cached) = take_cached(path, Access::Write)
    {
        (cached.file, cached.cursor)
    } else {
        invalidate_cache();
        match regular(OpenOptions::new().write(true).create(create), path) {
            Ok((file, _)) => (file, 0),
            Err(outcome) => return outcome,
        }
    };
    if offset != cursor
        && let Err(error) = file.seek(SeekFrom::Start(offset))
    {
        return failure::failed(&error);
    }
    if let Err(error) = file.write_all(bytes) {
        return failure::failed(&error);
    }
    let written = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
    let reached = offset.saturating_add(written);
    if shorten {
        if let Err(error) = file.set_len(reached) {
            return failure::failed(&error);
        }
    } else if !bytes.is_empty() {
        store_cached(CachedFile {
            path: path.to_path_buf(),
            access: Access::Write,
            file,
            size: 0,
            cursor: reached,
        });
    }
    FileOutcome::Written { bytes: written }
}

/// Opens `path` without waiting for a peer to open it too, and accepts only a regular file.
///
/// The kind is read from the descriptor rather than from the path, so what was checked is what
/// is then read or written, whatever a workload renames into place meanwhile. Opening a
/// directory for reading succeeds and only the read fails, so the check also names that cause
/// instead of letting the read report it as an unclassified failure.
fn regular(options: &mut OpenOptions, path: &Path) -> Result<(File, u64), FileOutcome> {
    let file = options
        .custom_flags(OPEN_FLAGS)
        .open(path)
        .map_err(|error| match error.raw_os_error() {
            // A FIFO nobody reads, or a device with nothing behind it, opened for writing.
            Some(libc::ENXIO) => FileOutcome::Failed(FileFailure::WrongKind),
            _ => failure::failed(&error),
        })?;
    match file.metadata() {
        Ok(metadata) if metadata.is_file() => Ok((file, metadata.len())),
        Ok(_) => Err(FileOutcome::Failed(FileFailure::WrongKind)),
        Err(error) => Err(failure::failed(&error)),
    }
}

/// Fills as much of the buffer as the file has, returning how many bytes arrived.
///
/// A single `read` may return less than the file holds for reasons that are not the end of it,
/// so a short read is retried; only a zero-length one means the file ended.
fn fill(file: &mut File, bytes: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < bytes.len() {
        match file.read(&mut bytes[filled..]) {
            Ok(0) => break,
            Ok(count) => filled += count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(filled)
}
