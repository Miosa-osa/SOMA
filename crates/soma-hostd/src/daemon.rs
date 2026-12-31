//! The minimal Host daemon: one Host Runtime served over one Unix `SOCK_SEQPACKET` socket.
//!
//! One request frame yields one reply frame.
//! The daemon holds the [`Runtime`], which is why an Instance outlives the client that
//! created it: a client owns nothing but its connection, and closing that connection ends
//! only the connection.
//! Each connection is served on its own thread, one request at a time, so requests of different
//! clients run at the same time.
//! The skeleton does not authenticate its peer; the library is the deliverable and the daemon is
//! the smallest honest composition of it.

#![allow(unsafe_code)]
// Socket ABI values are fixed-width by definition; the casts below convert `libc` constants
// and structure sizes whose ranges are bounded by the kernel structures they describe.
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap
)]

mod dispatch;
mod lifecycle;

pub use dispatch::{handle, launch_bytes};

use std::{
    ffi::CString,
    fmt,
    fs::{self, File, OpenOptions, TryLockError},
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::{ffi::OsStrExt, fs::OpenOptionsExt},
    },
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
};

use crate::{
    FailureCode, MAX_FRAME, Reply, Request, ResourceBroker, Runtime, VolumeStore, WorkerLauncher,
    failure_code,
};

mod accept;

/// Why the daemon could not serve.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DaemonError {
    /// The socket path is unusable.
    SocketPath,
    /// A socket call failed with the errno.
    Socket(i32),
    /// `bind` failed with the errno.
    Bind(i32),
    /// `listen` failed with the errno.
    Listen(i32),
    /// `accept4` failed with the errno.
    Accept(i32),
}

impl fmt::Display for DaemonError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SocketPath => formatter.write_str("socket path is unusable"),
            Self::Socket(errno) => write!(formatter, "socket failed with errno {errno}"),
            Self::Bind(errno) => write!(formatter, "bind failed with errno {errno}"),
            Self::Listen(errno) => write!(formatter, "listen failed with errno {errno}"),
            Self::Accept(errno) => write!(formatter, "accept failed with errno {errno}"),
        }
    }
}

impl std::error::Error for DaemonError {}

/// The most connections this daemon serves at once.
///
/// Short-lived clients close their connection after each exchange, while burst fanout and older
/// persistent clients can hold many sockets concurrently, so the ceiling leaves wide headroom
/// without costing idle threads or memory.
const MAXIMUM_CONNECTIONS: usize = 4096;

/// Listen queue depth for incoming `SOCK_SEQPACKET` connections.
///
/// Sized for concurrent launch and fork bursts rather than single-digit serial clients so
/// simultaneous `connect` calls do not spill out of the accept queue with `EAGAIN`.
const LISTEN_BACKLOG: libc::c_int = 1024;

/// Serves `runtime` on `socket` until the listener fails.
///
/// Running out of descriptors or memory is not the listener failing: the connections being served
/// give some back, so it is waited out.
///
/// Each connection is served on its own thread, because a connection is served for as long as its
/// client lives: serving one on the accept loop would hold the daemon away from every client
/// behind it.
///
/// One daemon serves a socket path at a time: the daemon holds an exclusive lock on the sibling
/// file `<socket>.lock` for as long as it lives, and leaves that file behind when it exits.
///
/// # Errors
///
/// Returns the listener failure, which is `Bind(EADDRINUSE)` when another daemon holds the
/// path's lock or still answers on the path.
pub fn serve<L, R, V>(
    runtime: &Arc<Runtime<L, R>>,
    volumes: &Arc<V>,
    socket: &Path,
) -> Result<(), DaemonError>
where
    L: WorkerLauncher + Send + Sync + 'static,
    R: ResourceBroker + Send + Sync + 'static,
    V: VolumeStore + Send + Sync + 'static,
{
    let listener = listen(socket)?;
    let open = Arc::new(AtomicUsize::new(0));
    loop {
        let connection = accept::next(&listener.socket)?;
        // One above the ceiling closes as it is accepted, which the client reads as a closed
        // connection rather than as a daemon that never answers.
        if open.fetch_add(1, Ordering::AcqRel) >= MAXIMUM_CONNECTIONS {
            open.fetch_sub(1, Ordering::AcqRel);
            continue;
        }
        let runtime = Arc::clone(runtime);
        let volumes = Arc::clone(volumes);
        let serving = Arc::clone(&open);
        let served = thread::Builder::new()
            .name(String::from("soma-hostd-connection"))
            .spawn(move || {
                serve_connection(&runtime, volumes.as_ref(), &connection);
                serving.fetch_sub(1, Ordering::AcqRel);
            });
        if served.is_err() {
            open.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

fn serve_connection<L: WorkerLauncher, R: ResourceBroker, V: VolumeStore>(
    runtime: &Arc<Runtime<L, R>>,
    volumes: &V,
    connection: &OwnedFd,
) {
    let mut frame = [0_u8; MAX_FRAME + 1];
    loop {
        // SAFETY: `frame` is a valid writable buffer of exactly the passed length.
        let received = unsafe {
            libc::recv(
                connection.as_raw_fd(),
                frame.as_mut_ptr().cast(),
                frame.len(),
                0,
            )
        };
        if received <= 0 {
            return;
        }
        let reply = match Request::decode(&frame[..received as usize]) {
            Ok(request) => handle(runtime, volumes, request),
            Err(_) => Reply::Failed(failure_code(FailureCode::Protocol)),
        };
        let bytes = reply.encode();
        // SAFETY: `bytes` is a valid buffer for its full length.
        let sent = unsafe {
            libc::send(
                connection.as_raw_fd(),
                bytes.as_ptr().cast(),
                bytes.len(),
                libc::MSG_NOSIGNAL,
            )
        };
        if sent < 0 {
            return;
        }
    }
}

fn errno() -> i32 {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

/// A fresh `SOCK_SEQPACKET` socket with `flags` added.
fn seqpacket(flags: libc::c_int) -> Result<OwnedFd, DaemonError> {
    // SAFETY: `socket` has no memory preconditions; the descriptor is checked before ownership
    // is taken.
    let raw = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_SEQPACKET | flags, 0) };
    if raw < 0 {
        return Err(DaemonError::Socket(errno()));
    }
    // SAFETY: `raw` is a freshly created descriptor owned by nothing else.
    Ok(unsafe { OwnedFd::from_raw_fd(raw) })
}

/// Takes the lock that makes this daemon the only one starting or serving on `path`.
///
/// The lock is an exclusive `flock` on the sibling file `<path>.lock`, held until the daemon
/// exits and released by the kernel when it dies.
/// A daemon between `bind` and `listen` refuses connections exactly as a dead one does, so the
/// probe in [`clear_abandoned`] alone would let a second daemon unlink a live daemon's name.
/// The file is never removed: unlinking it would let two daemons lock two different inodes.
fn lock_path(path: &Path) -> Result<File, DaemonError> {
    let mut name = path.as_os_str().to_os_string();
    name.push(".lock");
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(name)
        .map_err(|error| DaemonError::Bind(error.raw_os_error().unwrap_or(0)))?;
    match lock.try_lock() {
        Ok(()) => Ok(lock),
        Err(TryLockError::WouldBlock) => Err(DaemonError::Bind(libc::EADDRINUSE)),
        Err(TryLockError::Error(error)) => {
            Err(DaemonError::Bind(error.raw_os_error().unwrap_or(0)))
        }
    }
}

/// Removes what a dead daemon left at `address`, and refuses a path a live listener answers on.
///
/// The caller holds the path's lock, so no daemon that takes it is starting here.
/// The probe still runs for a listener that never takes that lock, such as an older daemon:
/// one that answers is not displaced.
/// An older daemon caught between its own `bind` and `listen` is not told apart from a dead
/// one, so old and new daemons must not be started on one path at the same time.
fn clear_abandoned(path: &Path, address: &libc::sockaddr_un) -> Result<(), DaemonError> {
    let probe = seqpacket(libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK)?;
    // SAFETY: `address` is fully initialised and its exact size is passed.
    let connected = unsafe {
        libc::connect(
            probe.as_raw_fd(),
            std::ptr::from_ref(address).cast(),
            std::mem::size_of::<libc::sockaddr_un>() as libc::socklen_t,
        )
    };
    match if connected == 0 { 0 } else { errno() } {
        libc::ENOENT => Ok(()),
        libc::ECONNREFUSED => {
            let _ = fs::remove_file(path);
            Ok(())
        }
        // Connected, or queued behind a full backlog: a daemon is serving here.
        0 | libc::EAGAIN => Err(DaemonError::Bind(libc::EADDRINUSE)),
        unknown => Err(DaemonError::Bind(unknown)),
    }
}

/// The listening socket and the path lock that has to live exactly as long as it does.
struct Listener {
    socket: OwnedFd,
    _lock: File,
}

fn listen(path: &Path) -> Result<Listener, DaemonError> {
    let c_path = CString::new(path.as_os_str().as_bytes()).map_err(|_| DaemonError::SocketPath)?;
    if c_path.as_bytes().len() >= 108 {
        return Err(DaemonError::SocketPath);
    }
    // SAFETY: `sockaddr_un` is a plain C aggregate for which all-zero bytes are valid.
    let mut address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    address.sun_family = libc::AF_UNIX as libc::sa_family_t;
    for (slot, byte) in address.sun_path.iter_mut().zip(c_path.as_bytes()) {
        *slot = *byte as libc::c_char;
    }
    let lock = lock_path(path)?;
    clear_abandoned(path, &address)?;
    let listener = seqpacket(libc::SOCK_CLOEXEC)?;
    // SAFETY: `address` is fully initialised and its exact size is passed.
    let bound = unsafe {
        libc::bind(
            listener.as_raw_fd(),
            (&raw const address).cast(),
            std::mem::size_of::<libc::sockaddr_un>() as libc::socklen_t,
        )
    };
    if bound != 0 {
        return Err(DaemonError::Bind(errno()));
    }
    // SAFETY: `listen` only reads the descriptor and backlog.
    if unsafe { libc::listen(listener.as_raw_fd(), LISTEN_BACKLOG) } != 0 {
        return Err(DaemonError::Listen(errno()));
    }
    Ok(Listener {
        socket: listener,
        _lock: lock,
    })
}
