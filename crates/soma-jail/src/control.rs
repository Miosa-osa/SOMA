//! The supervisor's end of one jailed process's control socket.
//!
//! A jailed process may not create, bind, listen on, or accept a socket: all four are in the
//! documented denial surface, and the compiled filter kills them in both phases. Any conversation
//! with the supervisor has to exist before the worker does. The launcher seals one end of a
//! connected `SOCK_SEQPACKET` pair into the manifest.
//!
//! `SOCK_SEQPACKET` is what makes the exchange framing-free: one packet out is one request and
//! one packet in is one reply, so neither side has a length prefix to get wrong and an
//! oversized packet is truncated by the kernel and then refused by the decoder rather than
//! being read as a shorter valid one.

#![allow(unsafe_code)]

use std::io;
use std::mem::size_of;
use std::os::fd::{AsFd, AsRawFd as _, BorrowedFd, FromRawFd as _, OwnedFd};
use std::time::Duration;

/// Minimum send and receive buffer size requested on each end of a control socket pair.
///
/// Linux bounds one `AF_UNIX` `SOCK_SEQPACKET` datagram by the sender's `SO_SNDBUF`, so raising
/// both ends to at least 256 KiB ensures control packets up to 144 KiB cross whole without
/// `EMSGSIZE` even when `net.core.wmem_default` is smaller.
const MIN_SOCKET_BUFFER_BYTES: libc::c_int = 256 * 1024;

/// Why a control exchange did not complete.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ControlError {
    /// The pair could not be created.
    Unavailable(i32),
    /// The whole packet did not leave, so the peer never saw a complete request.
    Truncated,
    /// The peer sent nothing before the deadline, or is gone.
    Silent,
}

impl std::fmt::Display for ControlError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unavailable(errno) => write!(formatter, "control socket unavailable: {errno}"),
            Self::Truncated => write!(formatter, "control packet was not sent whole"),
            Self::Silent => write!(formatter, "no control packet arrived"),
        }
    }
}

impl std::error::Error for ControlError {}

/// One end of a connected control socket.
#[derive(Debug)]
pub struct ControlSocket {
    socket: OwnedFd,
}

impl ControlSocket {
    /// Creates a connected pair: the supervisor's end and the end sealed into the manifest.
    ///
    /// # Errors
    ///
    /// Returns [`ControlError::Unavailable`] with the `socketpair` errno.
    pub fn pair() -> Result<(Self, OwnedFd), ControlError> {
        let mut fds = [0 as libc::c_int; 2];
        let kind = libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC;
        // SAFETY: `fds` is valid storage for two descriptors.
        if unsafe { libc::socketpair(libc::AF_UNIX, kind, 0, fds.as_mut_ptr()) } != 0 {
            return Err(ControlError::Unavailable(errno()));
        }
        for fd in fds {
            raise_socket_buffer(fd, libc::SO_SNDBUF, MIN_SOCKET_BUFFER_BYTES);
            raise_socket_buffer(fd, libc::SO_RCVBUF, MIN_SOCKET_BUFFER_BYTES);
        }
        // SAFETY: both descriptors were just created and nothing else owns them.
        let (supervisor, worker) =
            unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
        Ok((Self { socket: supervisor }, worker))
    }

    /// Adopts one already-connected end.
    #[must_use]
    pub const fn adopt(socket: OwnedFd) -> Self {
        Self { socket }
    }

    /// Sends one whole packet.
    ///
    /// A peer that has already gone is reported rather than signalled: `MSG_NOSIGNAL` keeps a
    /// dead worker from killing the supervisor that was talking to it.
    ///
    /// # Errors
    ///
    /// Returns [`ControlError::Truncated`] when the packet did not leave whole.
    pub fn send(&self, text: &str) -> Result<(), ControlError> {
        self.send_bytes(text.as_bytes())
    }

    /// Sends one whole binary packet.
    ///
    /// # Errors
    /// Returns [`ControlError::Truncated`] when the packet did not leave whole.
    pub fn send_bytes(&self, packet: &[u8]) -> Result<(), ControlError> {
        // SAFETY: the pointer and length describe a live byte slice.
        let sent = unsafe {
            libc::send(
                self.socket.as_raw_fd(),
                packet.as_ptr().cast(),
                packet.len(),
                libc::MSG_NOSIGNAL,
            )
        };
        if usize::try_from(sent).is_ok_and(|count| count == packet.len()) {
            Ok(())
        } else {
            Err(ControlError::Truncated)
        }
    }

    /// Receives one packet of at most `capacity` bytes, waiting at most `within`.
    ///
    /// # Errors
    ///
    /// Returns [`ControlError::Silent`] when the deadline passes first or the peer is gone.
    pub fn receive(&self, capacity: usize, within: Duration) -> Result<String, ControlError> {
        let mut buffer = vec![0_u8; capacity];
        let count = self.receive_into(&mut buffer, within)?;
        buffer.truncate(count);
        String::from_utf8(buffer).map_err(|_| ControlError::Silent)
    }

    /// Receives one whole packet into the caller's buffer.
    ///
    /// # Errors
    /// Returns [`ControlError::Silent`] on timeout or closure and
    /// [`ControlError::Truncated`] if the packet exceeds the buffer.
    pub fn receive_into(&self, buffer: &mut [u8], within: Duration) -> Result<usize, ControlError> {
        let mut poll = libc::pollfd {
            fd: self.socket.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let millis = libc::c_int::try_from(within.as_millis()).unwrap_or(libc::c_int::MAX);
        // SAFETY: `poll` receives one valid `pollfd` and its count.
        if unsafe { libc::poll(&raw mut poll, 1, millis) } <= 0 {
            return Err(ControlError::Silent);
        }
        // SAFETY: the pointer and length describe valid writable storage.
        let received = unsafe {
            libc::recv(
                self.socket.as_raw_fd(),
                buffer.as_mut_ptr().cast(),
                buffer.len(),
                libc::MSG_TRUNC,
            )
        };
        let count = usize::try_from(received)
            .ok()
            .filter(|count| *count > 0)
            .ok_or(ControlError::Silent)?;
        if count > buffer.len() {
            return Err(ControlError::Truncated);
        }
        Ok(count)
    }
}

impl AsFd for ControlSocket {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.socket.as_fd()
    }
}

fn raise_socket_buffer(fd: libc::c_int, option: libc::c_int, min_bytes: libc::c_int) {
    let mut current: libc::c_int = 0;
    let mut len = libc::socklen_t::try_from(size_of::<libc::c_int>()).expect("c_int fits socklen");
    // SAFETY: `current` and `len` point to valid writable storage of size `c_int`.
    let got = unsafe {
        libc::getsockopt(
            fd,
            libc::SOL_SOCKET,
            option,
            (&raw mut current).cast(),
            &raw mut len,
        )
    };
    if got == 0 && current >= min_bytes {
        return;
    }
    let val_len = libc::socklen_t::try_from(size_of::<libc::c_int>()).expect("c_int fits socklen");
    // SAFETY: `min_bytes` is a valid `c_int` buffer size option value.
    let _ignored = unsafe {
        libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            option,
            (&raw const min_bytes).cast(),
            val_len,
        )
    };
}

fn errno() -> i32 {
    io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_socket_pair_carries_144_kib_seqpacket_whole() {
        let (supervisor, worker_fd) = ControlSocket::pair().expect("pair");
        let worker = ControlSocket::adopt(worker_fd);
        let payload = vec![b'a'; 144 * 1024];
        let handle = std::thread::spawn(move || {
            let mut received = vec![0_u8; 144 * 1024];
            let count = worker
                .receive_into(&mut received, Duration::from_secs(5))
                .expect("receive 144 KiB");
            received.truncate(count);
            received
        });
        supervisor.send_bytes(&payload).expect("send 144 KiB");
        assert_eq!(handle.join().expect("worker"), payload);
    }
}
