//! One bounded filesystem operation against a live Instance.
//!
//! The six operations here are the ones the provider contract names, and each is one call: a
//! caller reads a file, writes a file, makes a directory, lists a directory, asks whether a path
//! exists, or removes a path. Nothing here is a filesystem abstraction. It is the portable shape
//! of a request that a backend forwards to the guest that will actually perform it.
//!
//! Paths are bytes rather than text, because a guest path is not required to be UTF-8, and file
//! contents are bytes for the same reason: a surface that carried them as strings would corrupt
//! every file that is not valid UTF-8, quietly.
//!
//! Whether a path is admissible is the guest's decision and is taken inside the guest. This
//! facade bounds only what it must bound to keep one call one bounded unit of work: how many
//! bytes of a file one call will hold in host memory.

mod answer;
mod caller;
mod path;

pub use answer::{FileAnswer, FileEntry, FileKind, FileMetadata, FileObservation, FileRefusal};
pub use caller::FileCaller;
pub use path::{MAX_GUEST_PATH_BYTES, PathRejected, check_guest_path};

use core::fmt;

use serde::{Deserialize, Serialize};

use crate::{InstanceId, OperationId};

/// Largest number of bytes one read or write through this facade will move.
///
/// A guest file can be any size the sandbox grew it to, so a call that named a file without
/// bounding it would let the guest decide how much host memory the call takes. The bound is
/// stated here, once, rather than left to each surface to remember.
/// Four mebibytes is the working figure. A hosted machine relays this operation to the process
/// holding it as one bounded JSON line, where a byte becomes up to four characters, so the bound
/// has to leave the relayed form comfortably inside the line ceiling that path already enforces.
pub const MAX_FILE_BYTES: usize = 4 << 20;

/// What a caller asks of one Instance's filesystem.
#[derive(Clone, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FileOperation {
    /// Reads the whole file at `path`, for at most [`MAX_FILE_BYTES`].
    Read {
        /// Absolute guest path.
        path: Vec<u8>,
    },
    /// Replaces the file at `path` with exactly `bytes`, creating it when absent.
    Write {
        /// Absolute guest path.
        path: Vec<u8>,
        /// The exact contents the file ends up with.
        bytes: Vec<u8>,
    },
    /// Creates the directory at `path` and any missing parent of it.
    MakeDirectory {
        /// Absolute guest path.
        path: Vec<u8>,
    },
    /// Lists the directory at `path`.
    ReadDirectory {
        /// Absolute guest path.
        path: Vec<u8>,
    },
    /// Reports whether `path` exists and what it is.
    Exists {
        /// Absolute guest path.
        path: Vec<u8>,
    },
    /// Removes `path`, and its contents when `recursive` is set.
    Remove {
        /// Absolute guest path.
        path: Vec<u8>,
        /// Whether a directory is removed with its contents.
        recursive: bool,
    },
    /// Reports kind, size, permission bits, and modification time of `path`.
    ///
    /// Needs guest API level 2; an older guest answers [`FileRefusal::Unsupported`].
    Stat {
        /// Absolute guest path.
        path: Vec<u8>,
    },
    /// Moves `path` to `to`, atomically replacing a file already at `to`.
    ///
    /// Needs guest API level 2.
    Rename {
        /// Absolute guest path to move.
        path: Vec<u8>,
        /// Absolute guest path to move it to.
        to: Vec<u8>,
    },
    /// Reads at most `length` bytes of `path` from `offset`, for at most [`MAX_FILE_BYTES`].
    ///
    /// Needs guest API level 2.
    ReadRange {
        /// Absolute guest path.
        path: Vec<u8>,
        /// Byte offset to read from.
        offset: u64,
        /// Most bytes to return, at most [`MAX_FILE_BYTES`].
        length: u32,
    },
    /// Writes `bytes` into `path` at `offset`, for at most [`MAX_FILE_BYTES`].
    ///
    /// Needs guest API level 2.
    WriteRange {
        /// Absolute guest path.
        path: Vec<u8>,
        /// Byte offset to write at.
        offset: u64,
        /// Whether a missing file is created.
        create: bool,
        /// Whether the file ends where this write ends.
        shorten: bool,
        /// The bytes to write.
        bytes: Vec<u8>,
    },
    /// Sets the permission bits of an existing path, within `0o777`.
    ///
    /// Needs guest API level 2.
    SetMode {
        /// Absolute guest path.
        path: Vec<u8>,
        /// The permission bits to apply.
        mode: u32,
    },
    /// Lists the directory at `path` after skipping its first `offset` entries (ADR 0087).
    ///
    /// One listing carries a bounded number of entries and says whether more remain, so a caller
    /// reads a large directory by asking again from where the last listing ended. The order is
    /// the guest kernel's, which holds for a directory nothing changes meanwhile.
    /// It is its own operation, not a field of [`Self::ReadDirectory`], so a process built
    /// before it refuses it instead of answering the first page again.
    ReadDirectoryFrom {
        /// Absolute guest path.
        path: Vec<u8>,
        /// How many entries to skip.
        offset: u32,
    },
    /// Creates the directory at `path` with a stated mode, or without making its parents
    /// (ADR 0087).
    ///
    /// A mode needs guest API level 2, and applies to a directory this operation creates: one
    /// that already exists keeps its mode, and parents made on the way get the guest's default.
    MakeDirectoryWith {
        /// Absolute guest path.
        path: Vec<u8>,
        /// Whether missing parents are created and an existing directory is success.
        parents: bool,
        /// The permission bits the new directory gets, within `0o777`.
        mode: Option<u32>,
    },
    /// Replaces the file at `path` with exactly `bytes` in one step (ADR 0087).
    ///
    /// The bytes fill a hidden sibling that is then renamed over the target, so a reader sees the
    /// old file or the new one and never a mixture, and a transfer that stops part way leaves the
    /// target as it was. Needs guest API level 2.
    Replace {
        /// Absolute guest path.
        path: Vec<u8>,
        /// The exact contents the file ends up with.
        bytes: Vec<u8>,
    },
}

impl FileOperation {
    /// The path this operation names.
    #[must_use]
    pub fn path(&self) -> &[u8] {
        match self {
            Self::Read { path }
            | Self::Write { path, .. }
            | Self::MakeDirectory { path }
            | Self::ReadDirectory { path }
            | Self::Exists { path }
            | Self::Remove { path, .. }
            | Self::Stat { path }
            | Self::Rename { path, .. }
            | Self::ReadRange { path, .. }
            | Self::WriteRange { path, .. }
            | Self::SetMode { path, .. }
            | Self::ReadDirectoryFrom { path, .. }
            | Self::MakeDirectoryWith { path, .. }
            | Self::Replace { path, .. } => path,
        }
    }

    /// The operation's own name, as every surface reports it.
    #[must_use]
    pub const fn name(&self) -> &'static str {
        match self {
            Self::Read { .. } => "read",
            Self::Write { .. } | Self::Replace { .. } => "write",
            Self::MakeDirectory { .. } | Self::MakeDirectoryWith { .. } => "mkdir",
            Self::ReadDirectory { .. } | Self::ReadDirectoryFrom { .. } => "list",
            Self::Exists { .. } => "exists",
            Self::Remove { .. } => "remove",
            Self::Stat { .. } => "stat",
            Self::Rename { .. } => "rename",
            Self::ReadRange { .. } => "read_range",
            Self::WriteRange { .. } => "write_range",
            Self::SetMode { .. } => "chmod",
        }
    }
}

impl fmt::Debug for FileOperation {
    /// Names the operation and the sizes, and never the path or the bytes.
    ///
    /// A guest path and the contents of a guest file are tenant data, so neither may reach a log
    /// through a derived formatter. This mirrors the guest protocol's own redaction, which would
    /// otherwise be undone the moment a request was rebuilt on this side of the seam.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "FileOperation::{} {{ path: {} bytes",
            self.name(),
            self.path().len()
        )?;
        match self {
            Self::Write { bytes, .. }
            | Self::WriteRange { bytes, .. }
            | Self::Replace { bytes, .. } => {
                write!(formatter, ", contents: {} bytes }}", bytes.len())
            }
            Self::Rename { to, .. } => write!(formatter, ", to: {} bytes }}", to.len()),
            Self::Remove { recursive, .. } => write!(formatter, ", recursive: {recursive} }}"),
            _ => formatter.write_str(" }"),
        }
    }
}

/// One filesystem operation addressed to one exact Instance.
#[derive(Clone, Copy, Debug)]
pub struct FileRequest<'a> {
    operation_id: &'a OperationId,
    instance_id: &'a InstanceId,
    operation: &'a FileOperation,
    caller: Option<&'a FileCaller>,
}

impl<'a> FileRequest<'a> {
    pub(crate) const fn new(
        operation_id: &'a OperationId,
        instance_id: &'a InstanceId,
        operation: &'a FileOperation,
        caller: Option<&'a FileCaller>,
    ) -> Self {
        Self {
            operation_id,
            instance_id,
            operation,
            caller,
        }
    }

    #[must_use]
    pub const fn operation_id(&self) -> &OperationId {
        self.operation_id
    }

    #[must_use]
    pub const fn instance_id(&self) -> &InstanceId {
        self.instance_id
    }

    #[must_use]
    pub const fn operation(&self) -> &FileOperation {
        self.operation
    }

    /// Who to ask, when the backend has to wait before it sends this, whether it is still wanted.
    #[must_use]
    pub const fn caller(&self) -> Option<&FileCaller> {
        self.caller
    }
}
