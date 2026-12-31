//! Linux `AF_VSOCK` socket creation, buffer tuning, and connection to the host control port.

#![allow(unsafe_code)]

use std::io;
use std::os::unix::io::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::time::Instant;

use crate::timings::{self, Step};
use crate::{hold, hotplug, pid1};

use super::cid::await_local_cid;
use super::{CONTROL_VSOCK_PORT, MIN_TIMEOUT, StreamIo, TransportError};

/// Linux `AF_VSOCK` socket options from `<linux/vm_sockets.h>`.
const SO_VM_SOCKETS_BUFFER_SIZE: libc::c_int = 0;
const SO_VM_SOCKETS_BUFFER_MAX_SIZE: libc::c_int = 2;
/// Target 4 MiB vsock socket buffer for level-9 bulk 512 KiB pipelining.
const VSOCK_BUFFER_BYTES: u64 = 4 * 1024 * 1024;

/// Best-effort raise of the Linux `AF_VSOCK` receive/transmit buffer window before `connect()`.
fn tune_vsock_buffers(fd: libc::c_int) {
    let size = VSOCK_BUFFER_BYTES;
    let optlen = libc::socklen_t::try_from(std::mem::size_of::<u64>()).unwrap_or(8);
    // Raise the ceiling first so the kernel does not clamp `SO_VM_SOCKETS_BUFFER_SIZE` to 256 KiB.
    for opt in [SO_VM_SOCKETS_BUFFER_MAX_SIZE, SO_VM_SOCKETS_BUFFER_SIZE] {
        // SAFETY: `size` is a valid initialized `u64` and `optlen` is its exact byte size.
        let _ = unsafe {
            libc::setsockopt(
                fd,
                libc::AF_VSOCK,
                opt,
                (&raw const size).cast::<libc::c_void>(),
                optlen,
            )
        };
    }
}

/// Verifies the assigned CID and connects to the host control endpoint before the deadline.
///
/// # Errors
///
/// Returns a redacted device, socket, or connection failure.
pub fn connect_vsock(
    expected_cid: u32,
    deadline: Instant,
) -> Result<StreamIo<UnixStream>, TransportError> {
    timings::measure(Step::CidWait, || await_local_cid(expected_cid, deadline))?;
    let opened = Instant::now();
    // SAFETY: `socket` has no memory preconditions; the descriptor is checked before use.
    let fd = unsafe { libc::socket(libc::AF_VSOCK, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0) };
    if fd < 0 {
        return Err(TransportError::Socket(last_errno()));
    }
    // SAFETY: `fd` is a fresh descriptor owned by nothing else.
    let owned = unsafe { OwnedFd::from_raw_fd(fd) };
    tune_vsock_buffers(owned.as_raw_fd());
    let family = libc::sa_family_t::try_from(libc::AF_VSOCK)
        .map_err(|_| TransportError::Socket(libc::EINVAL))?;
    let address = libc::sockaddr_vm {
        svm_family: family,
        svm_reserved1: 0,
        svm_port: CONTROL_VSOCK_PORT,
        svm_cid: libc::VMADDR_CID_HOST,
        svm_zero: [0; 4],
    };
    let length = libc::socklen_t::try_from(std::mem::size_of::<libc::sockaddr_vm>())
        .map_err(|_| TransportError::Socket(libc::EINVAL))?;
    let timeout = deadline
        .saturating_duration_since(Instant::now())
        .max(MIN_TIMEOUT);
    let stream = UnixStream::from(owned);
    stream
        .set_write_timeout(Some(timeout))
        .map_err(|error| TransportError::Socket(errno_of(&error)))?;
    // SAFETY: `connect` reads exactly `length` bytes from the valid `sockaddr_vm` local.
    let connected = unsafe {
        libc::connect(
            stream.as_raw_fd(),
            (&raw const address).cast::<libc::sockaddr>(),
            length,
        )
    };
    if connected != 0 {
        return Err(TransportError::Connect(last_errno()));
    }
    timings::record(Step::VsockConnect, opened.elapsed());
    // Waiting for the next request is where an idle guest sits, so it is also where an orphan
    // that exits between commands is collected (SOMA#214) and post-hotplug scaling runs.
    Ok(StreamIo::new(stream).while_idle(|| {
        pid1::reap_due();
        hold::release_overdue();
        hotplug::rescale_if_memory_changed();
    }))
}

pub(super) fn errno_of(error: &io::Error) -> i32 {
    error.raw_os_error().unwrap_or(0)
}

pub(super) fn last_errno() -> i32 {
    errno_of(&io::Error::last_os_error())
}
