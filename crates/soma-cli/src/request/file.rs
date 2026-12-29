//! Turning the six file subcommands into the facade's filesystem request.
//!
//! The path is taken as operating system bytes and handed over unexamined. Whether it is a path
//! the sandbox will admit is the guest's decision, taken inside the guest, and a command line
//! that pre-approved one would be deciding something it cannot see.

use std::io::Read as _;

use soma::{FileMachineRequest, FileOperation, InstanceId};

use crate::cli::{FileArgs, FileCommand, FilePathArgs};

use super::{PreparedOperation, RequestError, operation_id};

pub(super) fn prepare(arguments: FileArgs) -> Result<PreparedOperation, RequestError> {
    let (target, operation) = match arguments.command {
        FileCommand::Read(target) => {
            let path = path(&target)?;
            (target, FileOperation::Read { path })
        }
        FileCommand::Mkdir(target) => {
            let path = path(&target)?;
            (target, FileOperation::MakeDirectory { path })
        }
        FileCommand::List(target) => {
            let path = path(&target)?;
            (target, FileOperation::ReadDirectory { path })
        }
        FileCommand::Exists(target) => {
            let path = path(&target)?;
            (target, FileOperation::Exists { path })
        }
        FileCommand::Remove(arguments) => {
            let path = path(&arguments.target)?;
            (
                arguments.target,
                FileOperation::Remove {
                    path,
                    recursive: arguments.recursive,
                },
            )
        }
        FileCommand::Write(arguments) => {
            let path = path(&arguments.target)?;
            let bytes = read_host_file(&arguments.content_file, soma::MAX_FILE_BYTES)?;
            (arguments.target, FileOperation::Write { path, bytes })
        }
    };
    soma::check_guest_path(operation.path()).map_err(|_| RequestError::Path)?;
    let instance_id = InstanceId::new(target.instance_id).map_err(|_| RequestError::Identity)?;
    Ok(PreparedOperation::File {
        request: FileMachineRequest::new(
            operation_id(target.operation_id)?,
            instance_id.clone(),
            operation,
        ),
        instance_id,
    })
}

/// The path exactly as the operating system gave it.
#[cfg(unix)]
#[allow(
    clippy::unnecessary_wraps,
    reason = "a Windows argument that is not Unicode is refused by the other definition"
)]
fn path(target: &FilePathArgs) -> Result<Vec<u8>, RequestError> {
    use std::os::unix::ffi::OsStrExt as _;
    Ok(target.path.as_bytes().to_vec())
}

/// The path in UTF-8, the encoding a Linux guest names it in.
///
/// A Windows argument is UTF-16, so there are no bytes to hand over as given. An argument that
/// is not valid Unicode has no UTF-8 form and is refused rather than altered.
#[cfg(not(unix))]
fn path(target: &FilePathArgs) -> Result<Vec<u8>, RequestError> {
    target
        .path
        .to_str()
        .map(|path| path.as_bytes().to_vec())
        .ok_or(RequestError::Path)
}

/// Reads the host file whose bytes a command sends, refusing one of more than `limit` bytes.
///
/// The size is checked before the read, so a file far larger than one call carries is refused
/// rather than read into memory first. That size says nothing about a pipe or a device, and a
/// file can grow, so the read ends one byte past the limit as well. Refusing is then the only
/// honest answer: a shortened write would put contents in the sandbox that match no file the
/// caller ever had.
pub(super) fn read_host_file(
    path: &std::path::Path,
    limit: usize,
) -> Result<Vec<u8>, RequestError> {
    let file = std::fs::File::open(path).map_err(|_| RequestError::Content)?;
    let size = file.metadata().map_err(|_| RequestError::Content)?.len();
    if size > limit as u64 {
        return Err(RequestError::ContentTooLarge);
    }
    let mut bytes = Vec::new();
    file.take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| RequestError::Content)?;
    if bytes.len() > limit {
        return Err(RequestError::ContentTooLarge);
    }
    Ok(bytes)
}
