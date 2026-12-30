//! The filesystem routes' request body and answer document.
//!
//! One body serves every operation, because they differ only in which fields they need and a
//! separate document per operation would repeat the instance, the path, and the operation
//! identity six times. A field the named operation does not use is refused rather than ignored,
//! so a caller that sent `content` to a directory listing learns it did.
//!
//! Contents cross as base64, exactly as command output already does on this service, because
//! guest bytes are not required to be UTF-8 and a surface that carried them as text would corrupt
//! every file that is not. Paths cross as JSON strings: a guest path is bytes and the guest still
//! validates it as bytes, but a JSON document cannot carry a byte string that is not UTF-8, so a
//! path this service can express is a UTF-8 one. The CLI passes the operating system's own bytes
//! and is not narrowed this way.

use std::time::Duration;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::Deserialize;
use soma::{FileMachineRequest, FileOperation, InstanceId, OperationId};

use crate::{envelope::ApiError, route::FilesystemOperation, version::ApiVersion};

mod report;

pub use report::{EntryReport, FilesystemReport};

/// The first API version whose file calls are answered as busy after [`FILE_TURN_WAIT`]. A request
/// that states an earlier one, or none, waits for its sandbox as it always has.
pub const FILE_BUSY_SINCE: ApiVersion = ApiVersion::new(1, 19);

/// How long a file call waits for its sandbox behind another operation, most often a command.
///
/// It is short of the 30 seconds that HTTP clients commonly wait, so that the caller learns that
/// nothing was done instead of having to guess.
pub const FILE_TURN_WAIT: Duration = Duration::from_secs(25);

/// The body every filesystem route accepts.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FilesystemBody {
    pub path: String,
    /// The exact bytes a write puts in the file, base64 encoded.
    #[serde(default)]
    pub content: Option<String>,
    /// Whether a remove may take a directory's contents with it.
    #[serde(default)]
    pub recursive: Option<bool>,
    /// The destination of a rename.
    #[serde(default)]
    pub to: Option<String>,
    /// Where a ranged read or write starts, or how many entries a listing skips.
    #[serde(default)]
    pub offset: Option<u64>,
    /// How many bytes a ranged read asks for.
    #[serde(default)]
    pub length: Option<u32>,
    /// The permission bits a chmod applies, or a mkdir gives the directory it creates.
    #[serde(default)]
    pub mode: Option<u32>,
    /// Whether a ranged write creates a missing file.
    #[serde(default)]
    pub create: Option<bool>,
    /// Whether a ranged write ends the file where it ends.
    #[serde(default)]
    pub shorten: Option<bool>,
    /// Whether a mkdir makes missing parents and accepts a directory already there.
    #[serde(default)]
    pub parents: Option<bool>,
    /// Whether a write replaces the file in one step instead of writing into it.
    #[serde(default)]
    pub atomic: Option<bool>,
    #[serde(default)]
    pub operation_id: Option<OperationId>,
}

impl FilesystemBody {
    /// Converts the parsed body into the facade's filesystem request.
    ///
    /// # Errors
    ///
    /// Returns a 400 refusal when the path is one the guest protocol will not carry, when a field
    /// the named operation does not use was supplied, or when a write carried no content or
    /// content that is not base64, and a 413 when the content exceeds the bytes one transfer
    /// will move.
    pub fn into_facade(
        self,
        instance_id: InstanceId,
        operation: FilesystemOperation,
    ) -> Result<FileMachineRequest, ApiError> {
        self.refuse_unused_fields(operation)?;
        let path = self.path.clone().into_bytes();
        soma::check_guest_path(&path).map_err(|rejected| ApiError::invalid(rejected.message()))?;
        let operation = match operation {
            FilesystemOperation::Stat
            | FilesystemOperation::Rename
            | FilesystemOperation::Chmod
            | FilesystemOperation::ReadRange
            | FilesystemOperation::WriteRange => self.level_two(operation, path)?,
            FilesystemOperation::Write => {
                let encoded = self
                    .content
                    .ok_or_else(|| ApiError::invalid("a write must carry the content to write"))?;
                refuse_recursive(self.recursive.is_some())?;
                let bytes = decode(&encoded)?;
                // The older operation is kept for a plain write, so a worker built before the
                // replacement still serves every request that does not ask for it.
                if self.atomic.unwrap_or(false) {
                    FileOperation::Replace { path, bytes }
                } else {
                    FileOperation::Write { path, bytes }
                }
            }
            FilesystemOperation::Remove => {
                refuse_content(self.content.is_some())?;
                FileOperation::Remove {
                    path,
                    recursive: self.recursive.unwrap_or(false),
                }
            }
            other => {
                refuse_content(self.content.is_some())?;
                refuse_recursive(self.recursive.is_some())?;
                match other {
                    FilesystemOperation::Read => FileOperation::Read { path },
                    FilesystemOperation::List => self.listing(path)?,
                    FilesystemOperation::MakeDirectory => self.directory(path)?,
                    FilesystemOperation::Exists => FileOperation::Exists { path },
                    _ => unreachable!("all are decided above"),
                }
            }
        };
        Ok(FileMachineRequest::new(
            crate::wire::operation_id(self.operation_id)?,
            instance_id,
            operation,
        ))
    }
}

impl FilesystemBody {
    /// Builds a guest API level 2 operation: stat, rename, chmod, and the ranged transfers.
    fn level_two(
        &self,
        operation: FilesystemOperation,
        path: Vec<u8>,
    ) -> Result<FileOperation, ApiError> {
        refuse_recursive(self.recursive.is_some())?;
        if operation != FilesystemOperation::WriteRange {
            refuse_content(self.content.is_some())?;
        }
        Ok(match operation {
            FilesystemOperation::Rename => {
                let to = self
                    .to
                    .clone()
                    .ok_or_else(|| ApiError::invalid("a rename must name its destination"))?
                    .into_bytes();
                soma::check_guest_path(&to)
                    .map_err(|rejected| ApiError::invalid(rejected.message()))?;
                FileOperation::Rename { path, to }
            }
            FilesystemOperation::Chmod => {
                let mode = self
                    .mode
                    .ok_or_else(|| ApiError::invalid("a chmod must carry the mode"))?;
                if mode > 0o777 {
                    return Err(ApiError::invalid("the mode must be within 0o777"));
                }
                FileOperation::SetMode { path, mode }
            }
            FilesystemOperation::ReadRange => {
                let length = self
                    .length
                    .ok_or_else(|| ApiError::invalid("a ranged read must carry a length"))?;
                if usize::try_from(length).map_or(true, |length| length > soma::MAX_FILE_BYTES) {
                    return Err(ApiError::invalid("the length exceeds one transfer"));
                }
                FileOperation::ReadRange {
                    path,
                    offset: self.offset.unwrap_or(0),
                    length,
                }
            }
            FilesystemOperation::WriteRange => {
                let encoded = self.content.as_deref().ok_or_else(|| {
                    ApiError::invalid("a ranged write must carry the content to write")
                })?;
                FileOperation::WriteRange {
                    path,
                    offset: self.offset.unwrap_or(0),
                    create: self.create.unwrap_or(false),
                    shorten: self.shorten.unwrap_or(false),
                    bytes: decode(encoded)?,
                }
            }
            _ => FileOperation::Stat { path },
        })
    }

    /// A listing from the stated offset, or from the start when none is stated.
    fn listing(&self, path: Vec<u8>) -> Result<FileOperation, ApiError> {
        match self.offset {
            None | Some(0) => Ok(FileOperation::ReadDirectory { path }),
            Some(offset) => u32::try_from(offset)
                .map(|offset| FileOperation::ReadDirectoryFrom { path, offset })
                .map_err(|_| ApiError::invalid("the offset exceeds what a listing can skip")),
        }
    }

    /// A mkdir, which keeps the older operation unless it states a mode or forbids parents.
    fn directory(&self, path: Vec<u8>) -> Result<FileOperation, ApiError> {
        if self.mode.is_some_and(|mode| mode > 0o777) {
            return Err(ApiError::invalid("the mode must be within 0o777"));
        }
        let parents = self.parents.unwrap_or(true);
        Ok(if parents && self.mode.is_none() {
            FileOperation::MakeDirectory { path }
        } else {
            FileOperation::MakeDirectoryWith {
                path,
                parents,
                mode: self.mode,
            }
        })
    }

    /// Refuses a field the named operation does not use, so a mistyped call is told so.
    fn refuse_unused_fields(&self, operation: FilesystemOperation) -> Result<(), ApiError> {
        use FilesystemOperation as Op;
        let allowed = |field: &str| match field {
            "to" => operation == Op::Rename,
            "offset" => matches!(operation, Op::ReadRange | Op::WriteRange | Op::List),
            "length" => operation == Op::ReadRange,
            "mode" => matches!(operation, Op::Chmod | Op::MakeDirectory),
            "create" | "shorten" => operation == Op::WriteRange,
            "parents" => operation == Op::MakeDirectory,
            "atomic" => operation == Op::Write,
            _ => false,
        };
        let present = [
            ("to", self.to.is_some()),
            ("offset", self.offset.is_some()),
            ("length", self.length.is_some()),
            ("mode", self.mode.is_some()),
            ("create", self.create.is_some()),
            ("shorten", self.shorten.is_some()),
            ("parents", self.parents.is_some()),
            ("atomic", self.atomic.is_some()),
        ];
        if present.iter().any(|(field, set)| *set && !allowed(field)) {
            return Err(ApiError::invalid(
                "this operation does not take one of the fields supplied",
            ));
        }
        Ok(())
    }
}

fn refuse_content(present: bool) -> Result<(), ApiError> {
    if present {
        return Err(ApiError::invalid("this operation does not take content"));
    }
    Ok(())
}

fn refuse_recursive(present: bool) -> Result<(), ApiError> {
    if present {
        return Err(ApiError::invalid(
            "this operation does not take a recursive flag",
        ));
    }
    Ok(())
}

fn decode(encoded: &str) -> Result<Vec<u8>, ApiError> {
    let bytes = STANDARD
        .decode(encoded)
        .map_err(|_| ApiError::invalid("the content field is not valid base64"))?;
    if bytes.len() > soma::MAX_FILE_BYTES {
        return Err(ApiError::new(
            413,
            "content_too_large",
            "the content exceeds the bytes one transfer will move",
            false,
        ));
    }
    Ok(bytes)
}
