//! Connecting to the broker, and how long each step of an exchange with it may take.
//!
//! The broker is another process, and one that accepts a connection and never answers would
//! otherwise hold its caller for good, with whatever the caller holds meanwhile. Every connection
//! therefore carries a limit from before it connects, so no exchange can be made without one.

use std::{
    mem,
    os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd},
    path::Path,
    ptr,
    time::Duration,
};

use super::ClientError;

/// How long the broker is given for each step of an exchange when the caller names no limit.
///
/// The broker's other requests delay its answer by at most half of this, so a broker that is busy
/// still answers. It is no bound on the work itself: a teardown runs several
/// tools one after the other, and a host on which each of them nears its own deadline can take
/// longer than this. The broker finishes a release cut off that way, and allows it to be asked
/// again.
/// Reconciliation, during which the broker serves nothing else, is outside both.
pub(super) const EXCHANGE: Duration = Duration::from_mins(1);

/// Connects to the broker at `path`, waiting at most `patience` for that and for each later packet.
pub(super) fn dial(path: &Path, patience: Duration) -> Result<OwnedFd, ClientError> {
    let address = sockaddr(path).ok_or(ClientError::Unreachable)?;
    // SAFETY: `socket` has no memory preconditions and the result is checked before it is
    // owned.
    let raw = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC, 0) };
    if raw < 0 {
        // This process or its host is short of something, which says nothing about a broker.
        return Err(ClientError::Protocol);
    }
    // SAFETY: `raw` is a freshly created descriptor owned by nothing else.
    let socket = unsafe { OwnedFd::from_raw_fd(raw) };
    limit(&socket, patience)?;
    // SAFETY: `address` is a live, fully initialised `sockaddr_un` of the passed length.
    let connected = unsafe {
        libc::connect(
            socket.as_raw_fd(),
            ptr::from_ref(&address).cast(),
            mem::size_of::<libc::sockaddr_un>() as libc::socklen_t,
        )
    };
    if connected != 0 {
        return Err(match std::io::Error::last_os_error().raw_os_error() {
            // A full backlog that did not drain in time is a broker that is there, and a
            // shortage or a signal here says nothing about one.
            Some(libc::EAGAIN | libc::EINTR | libc::ENFILE | libc::ENOBUFS | libc::ENOMEM) => {
                ClientError::Protocol
            }
            _ => ClientError::Unreachable,
        });
    }
    Ok(socket)
}

/// Bounds the connect, every send and every receive on `socket` to `patience` each.
pub(super) fn limit(socket: &OwnedFd, patience: Duration) -> Result<(), ClientError> {
    // The kernel reads zero as no limit, which is what this must never set.
    let patience = patience.max(Duration::from_millis(1));
    let timeout = libc::timeval {
        tv_sec: libc::time_t::try_from(patience.as_secs()).map_err(|_| ClientError::Protocol)?,
        tv_usec: libc::suseconds_t::from(patience.subsec_micros()),
    };
    for option in [libc::SO_SNDTIMEO, libc::SO_RCVTIMEO] {
        // SAFETY: the descriptor is open and the option buffer matches the passed length.
        let set = unsafe {
            libc::setsockopt(
                socket.as_raw_fd(),
                libc::SOL_SOCKET,
                option,
                (&raw const timeout).cast(),
                mem::size_of::<libc::timeval>() as libc::socklen_t,
            )
        };
        if set != 0 {
            return Err(ClientError::Protocol);
        }
    }
    Ok(())
}

/// Encodes one filesystem socket address, refusing a path the address cannot hold.
fn sockaddr(path: &Path) -> Option<libc::sockaddr_un> {
    use std::os::unix::ffi::OsStrExt as _;
    let bytes = path.as_os_str().as_bytes();
    // SAFETY: `sockaddr_un` is a plain C aggregate for which all-zero bytes are valid.
    let mut address: libc::sockaddr_un = unsafe { mem::zeroed() };
    address.sun_family = libc::AF_UNIX as libc::sa_family_t;
    // One byte is reserved for the terminator the kernel expects on a filesystem path.
    if bytes.is_empty() || bytes.len() >= address.sun_path.len() {
        return None;
    }
    for (slot, byte) in address.sun_path.iter_mut().zip(bytes) {
        *slot = *byte as libc::c_char;
    }
    Some(address)
}
