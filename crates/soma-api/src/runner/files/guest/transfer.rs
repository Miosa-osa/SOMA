//! Moving file contents in transfers the facade will carry.
//!
//! One facade call moves at most [`soma::MAX_FILE_BYTES`], so a file larger than that is read as
//! consecutive ranges and written as consecutive ranges. A write never edits its target in place:
//! it fills a temporary sibling, sets the sibling's mode, and renames it over the target, which
//! is what the platform's guest daemon does too, so a concurrent reader sees the old file or the
//! new one and never a mixture. A write that fails part way removes its sibling.
//!
//! Adding to an existing file is the one exception. Its other writers hold the file itself, so a
//! copy renamed over it, or cutting it back after a failure, would take the file from under them.
//! It is written in place, and a failure that may have left part of it there is
//! [`Stop::PartlyAppended`], which no caller is told to retry.
//!
//! It is written from the size the file had when the append began, because the guest's write names
//! an offset. What another process adds after that is overwritten, for as far as the append reaches.

use soma::{
    BackendFailureKind, FileAnswer, FileKind, FileOperation, FileRefusal, ManagedFailure,
    ManagedStateError,
};

use super::{GuestFiles, Stop, ask, kind_of, staged::Staged, stat};
use crate::runner::files::path::GuestPath;

/// The most one facade call moves.
const TRANSFER: usize = soma::MAX_FILE_BYTES;
/// The mode a written file ends with when the call names none, as on the platform.
const DEFAULT_FILE_MODE: u32 = 0o644;

/// Which part of a file a ranged read asks for.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Slice {
    /// The last `n` bytes.
    Tail(u64),
    /// `length` bytes from `offset`.
    Range { offset: u64, length: u64 },
}

/// What a ranged read returned: the bytes, where they start, and how big the whole file is.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct SliceRead {
    pub(crate) bytes: Vec<u8>,
    pub(crate) offset: u64,
    pub(crate) size: u64,
}

/// How a write treats the file already at its path.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Written {
    /// Add to the end of an existing file rather than replace it.
    pub(crate) append: bool,
    /// The permission bits a file this write creates gets.
    pub(crate) mode: Option<u32>,
}

/// Reads the whole file, refusing one larger than `cap` bytes as too large.
pub(crate) fn read_whole(
    guest: &mut dyn GuestFiles,
    path: &GuestPath,
    cap: usize,
) -> Result<Vec<u8>, Stop> {
    let mut contents = Vec::new();
    loop {
        let offset = len(&contents);
        let (bytes, end) = match read_range(guest, path, offset, TRANSFER) {
            Ok(read) => read,
            // A guest without ranged reads still reads a whole file of one transfer.
            Err(Stop::Refused(FileRefusal::Unsupported)) if offset == 0 => {
                match ask(
                    guest,
                    FileOperation::Read {
                        path: bytes_of(path),
                    },
                )? {
                    FileAnswer::Read { bytes } => (bytes, true),
                    _ => return Err(Stop::Unexpected),
                }
            }
            Err(stop) => return Err(stop),
        };
        if contents.len().saturating_add(bytes.len()) > cap {
            return Err(Stop::Refused(FileRefusal::TooLarge));
        }
        let empty = bytes.is_empty();
        contents.extend_from_slice(&bytes);
        if end {
            return Ok(contents);
        }
        // A ranged read that is not at the end returns at least one byte; one that returned
        // none would otherwise be asked again forever.
        if empty {
            return Err(Stop::Unexpected);
        }
    }
}

/// Reads part of a file, with where the part starts and how big the file is.
pub(crate) fn read_slice(
    guest: &mut dyn GuestFiles,
    path: &GuestPath,
    slice: Slice,
) -> Result<SliceRead, Stop> {
    let size = stat(guest, path)?.size;
    let (start, length) = match slice {
        Slice::Tail(count) => (size.saturating_sub(count), count.min(size)),
        Slice::Range { offset, length } => (offset.min(size), length),
    };
    let wanted = usize::try_from(length).unwrap_or(usize::MAX).min(TRANSFER);
    let bytes = if wanted == 0 || start >= size {
        Vec::new()
    } else {
        read_range(guest, path, start, wanted)?.0
    };
    let offset = match slice {
        Slice::Tail(_) => size.saturating_sub(len(&bytes)),
        Slice::Range { .. } => start,
    };
    Ok(SliceRead {
        bytes,
        offset,
        size,
    })
}

/// Writes `contents` to `path` and returns the size the file has afterwards.
pub(crate) fn write(
    guest: &mut dyn GuestFiles,
    path: &GuestPath,
    contents: &[u8],
    how: Written,
) -> Result<u64, Stop> {
    if how.append {
        match stat(guest, path) {
            Ok(found) => return append(guest, path, found.size, contents),
            Err(Stop::Refused(FileRefusal::NotFound)) => {}
            Err(stop) => return Err(stop),
        }
    }
    let existing = if how.mode.is_some() && !how.append {
        kind_of(guest, path)?
    } else {
        None
    };
    // The mode applies to a file this write brings into being, as the platform's contract says;
    // replacing an existing file leaves it at the default, as the platform's guest daemon does.
    let mode = match (existing, how.mode) {
        (None, Some(mode)) => mode,
        _ => DEFAULT_FILE_MODE,
    };
    if existing == Some(FileKind::Directory) {
        return Err(Stop::Refused(FileRefusal::WrongKind));
    }
    let mut staged = Staged::begin(guest, path.clone())?;
    let published = staged
        .append(guest, contents)
        .and_then(|()| staged.settle(guest, mode))
        .and_then(|()| {
            staged.publish(guest).map_err(|stop| match stop {
                // A guest that refuses the rename did not do it.
                Stop::Refused(_) => stop,
                // Only here may the target hold the content, and the same append would add to it.
                _ if how.append && !never_asked(&stop) => Stop::PartlyAppended,
                _ => stop,
            })
        });
    if published.is_err() {
        staged.discard(guest);
    }
    published
}

/// Adds `contents` to the existing file at `path`, which was `start` bytes long.
fn append(
    guest: &mut dyn GuestFiles,
    path: &GuestPath,
    start: u64,
    contents: &[u8],
) -> Result<u64, Stop> {
    let mut end = start;
    // A write of no bytes opens the file as every other one does and adds nothing, so a file that
    // cannot be written to is refused here, with its cause and certainly unchanged.
    write_ranges(guest, path, &mut end, &[], false)?;
    // The guest writes one transfer as many records and opens the file for each, so a refusal from
    // here on, whatever its cause, may follow records that were written.
    match write_ranges(guest, path, &mut end, contents, false) {
        Ok(()) => Ok(end),
        Err(stop) if end == start && never_asked(&stop) => Err(stop),
        Err(_) => Err(Stop::PartlyAppended),
    }
}

/// Whether an operation that stopped this way is known not to have reached the guest.
const fn never_asked(stop: &Stop) -> bool {
    match stop {
        Stop::Failed(ManagedFailure::Backend(kind)) => matches!(
            kind,
            BackendFailureKind::MachineBusy
                | BackendFailureKind::SandboxPaused
                | BackendFailureKind::ResourceConflict
                | BackendFailureKind::Unsupported
        ),
        // An operation conflict is the engine finding that the backend, which was asked, answered
        // about another operation.
        Stop::Failed(ManagedFailure::State(ManagedStateError::OperationConflict))
        | Stop::Refused(_)
        | Stop::Unexpected
        | Stop::PartlyAppended => false,
        // The engine's own record refused the operation before any backend was asked.
        Stop::Failed(_) => true,
    }
}

/// Writes `contents` from `offset` in transfers, creating the file with the first one when asked,
/// and moves `offset` past each transfer the guest confirmed.
pub(super) fn write_ranges(
    guest: &mut dyn GuestFiles,
    path: &GuestPath,
    offset: &mut u64,
    contents: &[u8],
    create: bool,
) -> Result<(), Stop> {
    let mut chunks: Vec<&[u8]> = contents.chunks(TRANSFER).collect();
    if chunks.is_empty() {
        // An empty file is still one write, so it is created.
        chunks.push(&[]);
    }
    for (index, chunk) in chunks.iter().enumerate() {
        let operation = FileOperation::WriteRange {
            path: bytes_of(path),
            offset: *offset,
            create: create && index == 0,
            shorten: false,
            bytes: chunk.to_vec(),
        };
        match ask(guest, operation)? {
            FileAnswer::Written { .. } => *offset = offset.saturating_add(len(chunk)),
            _ => return Err(Stop::Unexpected),
        }
    }
    Ok(())
}

/// One ranged read: the bytes and whether they reached the end of the file.
pub(crate) fn read_range(
    guest: &mut dyn GuestFiles,
    path: &GuestPath,
    offset: u64,
    length: usize,
) -> Result<(Vec<u8>, bool), Stop> {
    let length = u32::try_from(length.min(TRANSFER)).map_err(|_| Stop::Unexpected)?;
    match ask(
        guest,
        FileOperation::ReadRange {
            path: bytes_of(path),
            offset,
            length,
        },
    )? {
        FileAnswer::Range { bytes, end } => Ok((bytes, end)),
        _ => Err(Stop::Unexpected),
    }
}

/// A name no caller chose and no two writes share, hidden as the platform's own staging files are.
pub(super) fn temporary_name() -> String {
    let unique = uuid::Uuid::new_v4().simple().to_string();
    format!(".soma-write-{}", &unique[..16])
}

fn bytes_of(path: &GuestPath) -> Vec<u8> {
    path.as_bytes().to_vec()
}

fn len(bytes: &[u8]) -> u64 {
    u64::try_from(bytes.len()).unwrap_or(u64::MAX)
}
