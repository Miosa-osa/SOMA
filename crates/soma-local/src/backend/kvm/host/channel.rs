//! Where a machine host listens, and the one line at a time its callers exchange with it.
//!
//! A host is addressed by the Instance it holds and by nothing else: its socket is named by the
//! Instance identity, so resolving an Instance to the process serving it is a path lookup rather
//! than a registry that could disagree with the processes that exist.

use std::{
    fs,
    io::{BufRead, ErrorKind, Read as _, Write},
    os::unix::{
        fs::PermissionsExt as _,
        net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
};

use serde::{Serialize, de::DeserializeOwned};
use soma::{BackendFailureKind, InstanceId};

use super::{HostFailure, wire::MAX_LINE_BYTES};

/// Only the owning user may address a machine host.
const PRIVATE: u32 = 0o700;

/// How many bytes of path a Unix domain socket address holds, terminator included.
///
/// `sockaddr_un.sun_path` on Linux. A `bind` past it fails with the same error as a missing
/// directory, which is why a state root one byte too deep reads as a host that would not start
/// rather than as a state root that cannot address one.
const MAX_SOCKET_PATH_BYTES: usize = 108;

pub(super) fn socket_path(directory: &Path, instance: &InstanceId) -> PathBuf {
    directory.join(format!("{}.sock", instance.as_str()))
}

/// Whether a machine host under `directory` can be addressed at all.
///
/// Every Instance identity is the same length, so this is a property of the directory rather
/// than of the request, and it is answered before a process is spawned. A hundred launches once
/// failed here as `backend_unavailable` with nothing said, because the state root was thirty-six
/// bytes deep and the socket name needs seventy-two.
pub(super) fn addressable(directory: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt as _;

    // 32 identity characters, `.sock`, the separator the join adds, and the terminator.
    let name = InstanceId::LENGTH + ".sock".len() + 1 + 1;
    directory.as_os_str().as_bytes().len() + name <= MAX_SOCKET_PATH_BYTES
}

/// Creates the socket directory, readable and writable only by its owner.
pub(super) fn prepare_directory(directory: &Path) -> Result<(), ()> {
    fs::create_dir_all(directory).map_err(|_| ())?;
    fs::set_permissions(directory, fs::Permissions::from_mode(PRIVATE)).map_err(|_| ())
}

/// Binds the host's socket, refusing rather than replacing one something already answers on.
pub(super) fn bind(socket: &Path) -> Result<UnixListener, ()> {
    if socket.exists() {
        match UnixStream::connect(socket) {
            // Nothing listens, so the file is the remains of a host that is gone.
            Err(error) if error.kind() == ErrorKind::ConnectionRefused => {
                fs::remove_file(socket).map_err(|_| ())?;
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            // A host answers, or this process could not find out whether one does.
            Ok(_) | Err(_) => return Err(()),
        }
    }
    let listener = UnixListener::bind(socket).map_err(|_| ())?;
    fs::set_permissions(socket, fs::Permissions::from_mode(PRIVATE)).map_err(|_| ())?;
    Ok(listener)
}

/// Connects to the host serving `instance`, clearing a socket nothing listens on.
///
/// Only two answers prove that nothing here serves this Instance: there is no socket, or the
/// kernel says no process listens on the one that exists. Any other failure is this process's own,
/// such as a full descriptor table, and says nothing about the host: the name stays, because it is
/// the only way to reach a machine that may well be running.
pub(super) fn connect(directory: &Path, instance: &InstanceId) -> Result<UnixStream, HostFailure> {
    let socket = socket_path(directory, instance);
    match UnixStream::connect(&socket) {
        Ok(stream) => Ok(stream),
        Err(error) if error.kind() == ErrorKind::NotFound => Err(HostFailure::Absent),
        Err(error) if error.kind() == ErrorKind::ConnectionRefused => {
            // Leaving it behind would make every later lookup report a host that is not there.
            let _ignored = fs::remove_file(&socket);
            Err(HostFailure::Absent)
        }
        Err(_) => Err(HostFailure::Refused(BackendFailureKind::Unavailable)),
    }
}

pub(super) fn write_line(writer: &mut impl Write, value: &impl Serialize) -> Result<(), ()> {
    let mut bytes = serde_json::to_vec(value).map_err(|_| ())?;
    bytes.push(b'\n');
    writer.write_all(&bytes).map_err(|_| ())?;
    writer.flush().map_err(|_| ())
}

/// Reads one bounded line, returning nothing when the peer is gone or the line is inadmissible.
pub(super) fn read_line<T: DeserializeOwned>(reader: &mut impl BufRead) -> Option<T> {
    let mut line = Vec::new();
    let mut bounded = reader.take(MAX_LINE_BYTES);
    bounded.read_until(b'\n', &mut line).ok()?;
    if line.is_empty() {
        return None;
    }
    serde_json::from_slice(&line).ok()
}
