//! The client end of one Unix `SOCK_SEQPACKET` connection to the Host daemon.
//!
//! The transport is deliberately the same one the daemon accepts rather than a stream with a
//! length prefix: one datagram is one frame, so a client can never read half a reply or two
//! replies as one, and the bound on a frame is enforced by the kernel.

#![allow(unsafe_code)]
// Socket ABI values are fixed-width by definition; the casts below convert `libc` constants
// and structure sizes whose ranges are bounded by the kernel structures they describe.
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap
)]

use std::{
    ffi::CString,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::ffi::OsStrExt,
    },
    path::Path,
    thread,
    time::{Duration, Instant},
};

use super::ClientError;
use crate::MAX_FRAME;

/// The longest Unix socket path the kernel accepts, including its terminator.
const SUN_PATH_LIMIT: usize = 108;
/// Pause between retries when a Unix `SOCK_SEQPACKET` accept queue is momentarily full.
const CONNECT_BACKOFF: Duration = Duration::from_millis(1);
/// Longest an unbounded connect waits out a transiently full accept queue before giving up.
const UNBOUNDED_CONNECT_WAIT: Duration = Duration::from_secs(2);

/// One connected client socket.
pub(super) struct Connection {
    socket: OwnedFd,
    /// When connecting, sending and receiving must all be over, if the caller set a bound.
    deadline: Option<Instant>,
}

impl Connection {
    /// Connects to the daemon listening on `path`.
    ///
    /// With `within`, the connect and the one exchange that follows share that much time, so a
    /// daemon that listens and never answers ends the call instead of holding its caller.
    pub(super) fn open(path: &Path, within: Option<Duration>) -> Result<Self, ClientError> {
        let deadline = within.map(|limit| Instant::now() + limit);
        let target =
            CString::new(path.as_os_str().as_bytes()).map_err(|_| ClientError::SocketPath)?;
        if target.as_bytes().len() >= SUN_PATH_LIMIT {
            return Err(ClientError::SocketPath);
        }
        // SAFETY: `socket` has no memory preconditions; the descriptor is checked before
        // ownership is taken.
        let raw =
            unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC, 0) };
        if raw < 0 {
            return Err(ClientError::Socket(errno()));
        }
        // SAFETY: `raw` is a freshly created descriptor owned by nothing else.
        let socket = unsafe { OwnedFd::from_raw_fd(raw) };
        // SAFETY: `sockaddr_un` is a plain C aggregate for which all-zero bytes are valid.
        let mut address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
        address.sun_family = libc::AF_UNIX as libc::sa_family_t;
        for (slot, byte) in address.sun_path.iter_mut().zip(target.as_bytes()) {
            *slot = *byte as libc::c_char;
        }
        bound(&socket, deadline).map_err(ClientError::Socket)?;
        connect_socket(&socket, &address, deadline)?;
        Ok(Self { socket, deadline })
    }

    /// Sends one request frame and returns the one reply frame it produced.
    pub(super) fn exchange(&self, request: &[u8]) -> Result<Vec<u8>, ClientError> {
        bound(&self.socket, self.deadline).map_err(ClientError::Send)?;
        // SAFETY: `request` is a valid buffer for its full length.
        let sent = unsafe {
            libc::send(
                self.socket.as_raw_fd(),
                request.as_ptr().cast(),
                request.len(),
                libc::MSG_NOSIGNAL,
            )
        };
        if sent < 0 || sent as usize != request.len() {
            return Err(ClientError::Send(errno()));
        }
        // The buffer is one byte longer than a legal frame so an oversized reply is truncated
        // by the kernel into a length no decoder accepts, rather than read as a valid frame.
        let mut frame = [0_u8; MAX_FRAME + 1];
        bound(&self.socket, self.deadline).map_err(ClientError::Receive)?;
        // SAFETY: `frame` is a valid writable buffer of exactly the passed length.
        let received = unsafe {
            libc::recv(
                self.socket.as_raw_fd(),
                frame.as_mut_ptr().cast(),
                frame.len(),
                0,
            )
        };
        // A zero length datagram is how a closed connection reads, and it carries no errno.
        if received <= 0 {
            return Err(ClientError::Receive(if received == 0 {
                0
            } else {
                errno()
            }));
        }
        Ok(frame[..received as usize].to_vec())
    }
}

/// Connects `socket` to `address`, retrying `EINTR` and transient `EAGAIN` queue pressure while
/// honouring `deadline` when set.
fn connect_socket(
    socket: &OwnedFd,
    address: &libc::sockaddr_un,
    deadline: Option<Instant>,
) -> Result<(), ClientError> {
    let mut unbounded_until = None;
    loop {
        // SAFETY: `address` is fully initialised and its exact size is passed.
        let connected = unsafe {
            libc::connect(
                socket.as_raw_fd(),
                std::ptr::from_ref(address).cast(),
                std::mem::size_of::<libc::sockaddr_un>() as libc::socklen_t,
            )
        };
        if connected == 0 {
            return Ok(());
        }
        let code = errno();
        match code {
            libc::EINTR => {
                if let Err(err) = bound(socket, deadline) {
                    return Err(if err == libc::ETIMEDOUT {
                        ClientError::Receive(libc::ETIMEDOUT)
                    } else {
                        ClientError::Socket(err)
                    });
                }
            }
            libc::EAGAIN => {
                if let Some(limit) = deadline {
                    let left = limit.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        // A bounded connect that ran out of time met a listener whose queue is
                        // full: a daemon that does not answer, not the absence of one.
                        return Err(ClientError::Receive(libc::ETIMEDOUT));
                    }
                    thread::sleep(CONNECT_BACKOFF.min(left));
                    if let Err(err) = bound(socket, deadline) {
                        return Err(if err == libc::ETIMEDOUT {
                            ClientError::Receive(libc::ETIMEDOUT)
                        } else {
                            ClientError::Socket(err)
                        });
                    }
                } else {
                    let retry_until = *unbounded_until
                        .get_or_insert_with(|| Instant::now() + UNBOUNDED_CONNECT_WAIT);
                    if Instant::now() >= retry_until {
                        return Err(ClientError::Connect(libc::EAGAIN));
                    }
                    thread::sleep(CONNECT_BACKOFF);
                }
            }
            _ => return Err(ClientError::Connect(code)),
        }
    }
}

/// Limits the socket's next blocking call to the time left before `deadline`, if there is one.
///
/// Returns the errno, which is `ETIMEDOUT` when no time is left.
fn bound(socket: &OwnedFd, deadline: Option<Instant>) -> Result<(), i32> {
    let Some(deadline) = deadline else {
        return Ok(());
    };
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
        return Err(libc::ETIMEDOUT);
    }
    // An all-zero value means no limit to the kernel, so a remainder under a microsecond is
    // rounded up to one.
    let limit = libc::timeval {
        tv_sec: left.as_secs() as libc::time_t,
        tv_usec: libc::suseconds_t::from(left.subsec_micros().max(1)),
    };
    for option in [libc::SO_SNDTIMEO, libc::SO_RCVTIMEO] {
        // SAFETY: `limit` is an initialised `timeval` that outlives the call, and its exact
        // size is passed.
        let set = unsafe {
            libc::setsockopt(
                socket.as_raw_fd(),
                libc::SOL_SOCKET,
                option,
                (&raw const limit).cast(),
                std::mem::size_of::<libc::timeval>() as libc::socklen_t,
            )
        };
        if set != 0 {
            return Err(errno());
        }
    }
    Ok(())
}

fn errno() -> i32 {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
}
