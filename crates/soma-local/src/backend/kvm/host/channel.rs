//! Where a machine host listens, and the one line at a time its callers exchange with it.
//!
//! A host is addressed by the Instance it holds and by nothing else: its socket is named by the
//! Instance identity, so resolving an Instance to the process serving it is a path lookup rather
//! than a registry that could disagree with the processes that exist.

use std::{
    fs::{self, File},
    io::{self, BufRead, BufReader, ErrorKind, Read, Write},
    os::unix::{
        fs::{MetadataExt as _, PermissionsExt as _},
        net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

use serde::{Serialize, de::DeserializeOwned};
use soma::InstanceId;

use super::{HostFailure, transport, wire::MAX_LINE_BYTES};

/// Only the owning user may address a machine host.
const PRIVATE: u32 = 0o700;

/// How many bytes of path a Unix domain socket address holds, terminator included.
///
/// `sockaddr_un.sun_path` on Linux. A `bind` past it fails with the same error as a missing
/// directory, which is why a state root one byte too deep reads as a host that would not start
/// rather than as a state root that cannot address one.
const MAX_SOCKET_PATH_BYTES: usize = 108;

/// How long a caller the serve loop answers has to take one line of its answer, all of it.
///
/// The loop writes every answer itself, so a caller that stops reading and stays connected would
/// otherwise hold it for good, and with it the release of the machine. It is longer than the two
/// minutes for which the runner waits on its own reader before it drops output (ADR 0112), so a
/// caller that is only waiting is not given up. The lines of one stream's output share it, as the
/// events of one stream share the runner's two minutes.
pub(super) const ANSWER_STALL: Duration = if cfg!(test) {
    Duration::from_millis(200)
} else {
    Duration::from_secs(150)
};

/// The most bytes given to the kernel at once by a write that has a deadline.
///
/// A socket's send timeout starts again for each buffer the kernel fills, and this fits in one.
const WRITE_STEP: usize = 16 * 1024;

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

/// Whether `socket` is the remains of a host that is gone; `false` when no socket is there.
///
/// Only those two answers leave the name free: there is no socket, or the kernel says no process
/// listens on the one that exists.
///
/// # Errors
///
/// A host answers, or this process could not find out whether one does.
fn abandoned(socket: &Path) -> Result<bool, ()> {
    match UnixStream::connect(socket) {
        Err(error) if error.kind() == ErrorKind::ConnectionRefused => Ok(true),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Ok(_) | Err(_) => Err(()),
    }
}

/// The sockets this process bound, by the file each name resolved to when it was bound.
fn bound() -> MutexGuard<'static, Vec<(PathBuf, u64, u64)>> {
    static BOUND: Mutex<Vec<(PathBuf, u64, u64)>> = Mutex::new(Vec::new());
    BOUND.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Runs `work` while this caller alone may bind or unlink a socket name in `socket`'s directory.
///
/// A name is replaced or removed in two steps, a look and an unlink, and a second host between
/// them would have its fresh socket unlinked by the first. The lock is on the directory, as the
/// live cgroup root's is, so no lock file outlives an Instance. It is held for a connect that is
/// refused at once, an unlink and a bind, or for the rename or unlink of the record of a jail
/// that is kept beside a socket.
pub(super) fn alone_in_directory<T>(socket: &Path, work: impl FnOnce() -> T) -> Result<T, ()> {
    let directory = File::open(socket.parent().ok_or(())?).map_err(|_| ())?;
    directory.lock().map_err(|_| ())?;
    Ok(work())
}

/// Binds the host's socket, refusing rather than replacing one something already answers on.
///
/// A name left by another process is unlinked only here and in [`forget_abandoned`], and in both
/// under the directory's lock with the look that justified it: of any number of hosts started for
/// one Instance, one binds and the rest find it answering.
pub(super) fn bind(socket: &Path) -> Result<UnixListener, ()> {
    // Asked once without the lock, so a live host too busy to accept delays this caller alone.
    abandoned(socket)?;
    alone_in_directory(socket, || {
        if abandoned(socket)? {
            fs::remove_file(socket).map_err(|_| ())?;
        }
        let listener = UnixListener::bind(socket).map_err(|_| ())?;
        fs::set_permissions(socket, fs::Permissions::from_mode(PRIVATE)).map_err(|_| ())?;
        let named = fs::symlink_metadata(socket).map_err(|_| ())?;
        let mut bound = bound();
        bound.retain(|(path, ..)| path != socket);
        bound.push((socket.to_path_buf(), named.dev(), named.ino()));
        Ok(listener)
    })?
}

/// Whether `socket` still names the socket this process bound there; `None` when this process
/// holds no socket bound there. Asked under the directory's lock ([`alone_in_directory`]), so
/// the answer holds for what the caller does next.
///
/// `Some(false)` is a name that is gone or is another file's now, which only a process that
/// unlinks without the lock does: one built before it. A name that could not be looked at is
/// not that.
pub(super) fn standing(socket: &Path) -> Option<bool> {
    let bound = bound();
    let (_, dev, ino) = bound.iter().find(|(path, ..)| path == socket)?;
    Some(match fs::symlink_metadata(socket) {
        Ok(now) => now.dev() == *dev && now.ino() == *ino,
        Err(error) => error.kind() != ErrorKind::NotFound,
    })
}

/// Removes the name of the socket this process bound and still holds, if the name is still it.
///
/// A host removes its name when it stops serving. By then another host may hold the name, when
/// this one's listener was shut down or its name already removed, and unlinking by name would
/// cut a running machine off from every caller. A name this process did not bind, or one that
/// resolves to another file now, is left alone. The listener the caller still holds keeps the
/// file it bound in existence, so no later socket can have been given the same file identity.
pub(super) fn unbind(socket: &Path, _held: &UnixListener) {
    let _ignored = alone_in_directory(socket, || {
        let mut bound = bound();
        let Some(at) = bound.iter().position(|(path, ..)| path == socket) else {
            return;
        };
        let (_, dev, ino) = bound.swap_remove(at);
        if fs::symlink_metadata(socket).is_ok_and(|now| now.dev() == dev && now.ino() == ino) {
            let _ignored = fs::remove_file(socket);
        }
    });
}

/// Removes a socket name that nothing listens on, for an Instance that is being released.
///
/// A host that was killed never removed its name, and no host binds the name of a released
/// Instance again, so without this the name would stay in the directory for good. It is the look
/// and unlink [`bind`] does, under the same lock, so the name of a host that bound in the meantime
/// answers and is left alone.
pub(super) fn forget_abandoned(socket: &Path) {
    let _ignored = alone_in_directory(socket, || {
        if abandoned(socket) == Ok(true) {
            let _ignored = fs::remove_file(socket);
        }
    });
}

/// Connects to the host serving `instance`.
///
/// Only two answers prove that nothing here serves this Instance: there is no socket, or the
/// kernel says no process listens on the one that exists. Any other failure is this process's own,
/// such as a full descriptor table, and says nothing about the host. Nothing was sent, so it is
/// answered as the refusal that ran nothing ([`transport::NOT_SENT`]).
///
/// The name is never removed here, whatever the answer. Between this caller's refused connect and
/// its unlink a new host can bind the same name, and the unlink would then remove the only way to
/// reach a running machine. A name nothing listens on answers every later lookup the same way.
/// The next host to bind it replaces it, and the release of its Instance removes it, each under
/// the directory's lock ([`forget_abandoned`]).
pub(super) fn connect(directory: &Path, instance: &InstanceId) -> Result<UnixStream, HostFailure> {
    let socket = socket_path(directory, instance);
    match UnixStream::connect(&socket) {
        Ok(stream) => Ok(stream),
        Err(error)
            if matches!(
                error.kind(),
                ErrorKind::NotFound | ErrorKind::ConnectionRefused
            ) =>
        {
            Err(HostFailure::Absent)
        }
        Err(_) => Err(transport::NOT_SENT),
    }
}

pub(super) fn write_line(writer: &mut impl Write, value: &impl Serialize) -> Result<(), ()> {
    let mut bytes = serde_json::to_vec(value).map_err(|_| ())?;
    bytes.push(b'\n');
    writer.write_all(&bytes).map_err(|_| ())?;
    writer.flush().map_err(|_| ())
}

/// Writes one line to a caller of the serve loop, all of it within [`ANSWER_STALL`].
pub(super) fn answer(stream: &UnixStream, value: &impl Serialize) -> Result<(), ()> {
    answer_within(stream, value, ANSWER_STALL)
}

/// Writes one line to a caller that has to take all of it `within`.
///
/// A write timeout alone bounds each wait, so a caller that reads a byte now and then would hold
/// whoever answers it for as long as it liked. Here every write is given what is left.
pub(super) fn answer_within(
    stream: &UnixStream,
    value: &impl Serialize,
    within: Duration,
) -> Result<(), ()> {
    struct Until<'a>(&'a UnixStream, Instant);

    impl Write for Until<'_> {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            let left = self.1.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(ErrorKind::TimedOut.into());
            }
            self.0.set_write_timeout(Some(left))?;
            self.0.write(&bytes[..bytes.len().min(WRITE_STEP)])
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    write_line(&mut Until(stream, Instant::now() + within), value)
}

/// Reads one bounded line, returning nothing when the peer is gone or the line is inadmissible.
pub(super) fn read_line<T: DeserializeOwned>(reader: &mut impl BufRead) -> Option<T> {
    read_line_of(reader, MAX_LINE_BYTES)
}

fn read_line_of<T: DeserializeOwned>(reader: &mut impl BufRead, most: u64) -> Option<T> {
    let mut line = Vec::new();
    let mut bounded = reader.take(most);
    bounded.read_until(b'\n', &mut line).ok()?;
    if line.is_empty() {
        return None;
    }
    serde_json::from_slice(&line).ok()
}

/// Reads the one line a caller that has connected states its request in, of at most `most`
/// bytes and all of it within `within`.
///
/// A read timeout alone bounds each read, so a caller that sends a byte now and then would hold
/// whoever listens to it for as long as it liked. Here every read is given what is left.
pub(super) fn hear<T: DeserializeOwned>(
    stream: &UnixStream,
    within: Duration,
    most: u64,
) -> Option<T> {
    struct Until<'a>(&'a UnixStream, Instant);

    impl Read for Until<'_> {
        fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
            let left = self.1.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(ErrorKind::TimedOut.into());
            }
            self.0.set_read_timeout(Some(left))?;
            self.0.read(bytes)
        }
    }

    let heard = read_line_of(
        &mut BufReader::new(Until(stream, Instant::now() + within)),
        most,
    );
    // What was left for the last read is not a limit for whoever reads the stream next.
    stream.set_read_timeout(Some(within)).ok()?;
    heard
}
