//! The wait for the vsock device to report the context identifier this launch assigned.

#![allow(unsafe_code)]

use std::os::unix::io::AsRawFd as _;
use std::thread;
use std::time::{Duration, Instant};

use crate::ioctl;

use super::{TransportError, errno_of, last_errno};

/// First wait after a vsock context-identifier read still reports the captured CID.
///
/// The transport-reset event that makes the driver re-read the CID is handled within
/// microseconds of the resume, so a flat 2 ms first wait was paid in full by every instance that
/// lost the race, which is more of them under host load.
pub(super) const FIRST_CID_POLL: Duration = Duration::from_micros(50);
/// Longest wait between context-identifier reads, for a driver that stays stale.
pub(super) const CID_POLL: Duration = Duration::from_millis(2);
const VSOCK_DEVICE: &str = "/dev/vsock";
const IOCTL_VM_SOCKETS_GET_LOCAL_CID: libc::c_ulong = 0x7b9;

/// Waits until the vsock device reports exactly the assigned CID, or the deadline passes.
///
/// On a cold boot the driver already read the assigned CID from configuration space, so the
/// first attempt succeeds. After a snapshot restore the VMM installs a fresh CID and queues
/// the transport-reset event that makes the driver re-read it, so the guest may briefly still
/// report the captured CID; polling turns that ordering into a bounded wait instead of a
/// spurious mismatch, and a genuinely wrong CID still fails closed at the deadline.
pub(super) fn await_local_cid(expected: u32, deadline: Instant) -> Result<(), TransportError> {
    await_cid_with(expected, deadline, read_local_cid, thread::sleep)
}

/// The waits between context-identifier reads: [`FIRST_CID_POLL`], doubling, saturating at
/// [`CID_POLL`]. Endless; the caller's deadline ends the wait.
pub(super) fn cid_polls() -> impl Iterator<Item = Duration> {
    std::iter::successors(Some(FIRST_CID_POLL), |poll| {
        Some(poll.saturating_mul(2).min(CID_POLL))
    })
}

pub(super) fn await_cid_with(
    expected: u32,
    deadline: Instant,
    mut read: impl FnMut() -> Result<u32, TransportError>,
    mut pause: impl FnMut(Duration),
) -> Result<(), TransportError> {
    let mut polls = cid_polls();
    loop {
        if read()? == expected {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(TransportError::CidMismatch);
        }
        pause(polls.next().unwrap_or(CID_POLL));
    }
}

fn read_local_cid() -> Result<u32, TransportError> {
    let device = std::fs::File::open(VSOCK_DEVICE)
        .map_err(|error| TransportError::Socket(errno_of(&error)))?;
    let mut cid: u32 = 0;
    // SAFETY: `IOCTL_VM_SOCKETS_GET_LOCAL_CID` writes one `u32` into the valid local.
    let result = unsafe {
        libc::ioctl(
            device.as_raw_fd(),
            ioctl::request(IOCTL_VM_SOCKETS_GET_LOCAL_CID),
            &raw mut cid,
        )
    };
    if result != 0 {
        return Err(TransportError::Socket(last_errno()));
    }
    Ok(cid)
}
