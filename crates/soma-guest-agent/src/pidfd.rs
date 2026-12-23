//! One process named by a descriptor instead of by a number.
//!
//! A process identifier names a process only until that process is reaped; afterwards the
//! kernel hands the same number to whoever is started next. As init the agent reaps with
//! `waitpid(-1)` at several points, so any number it keeps across one of them may already
//! belong to a stranger. A process descriptor keeps naming the one process it was opened for:
//! a signal through it reaches that process or nothing, and a wait through it collects that
//! process or reports that someone else already has.

#![allow(unsafe_code)]

use std::io;
use std::mem;
use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd};
use std::thread;
use std::time::{Duration, Instant};

/// Opens a descriptor for the process `pid`, or `None` when the kernel refuses one.
///
/// The caller must hold `pid` unreaped at the time of the call, which is what makes the
/// descriptor name the process the caller means.
pub fn open(pid: u32) -> Option<OwnedFd> {
    let pid = libc::pid_t::try_from(pid).ok()?;
    // SAFETY: `pidfd_open` takes a process identifier and a flags word by value and returns a new
    // descriptor or -1; it reads and writes no memory of this process.
    let raw = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
    let fd = libc::c_int::try_from(raw).ok().filter(|fd| *fd >= 0)?;
    // SAFETY: the kernel has just returned this descriptor, close-on-exec, and nothing else owns
    // it.
    Some(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// Sends `signal` to the process the descriptor names and returns whether it was there to
/// receive it.
///
/// Signal zero only asks the question. A process that has exited but not been reaped is still
/// there; one that has been reaped is not, whoever now holds its number.
pub fn signal(process: &OwnedFd, signal: libc::c_int) -> bool {
    let info: *const libc::siginfo_t = std::ptr::null();
    // SAFETY: `pidfd_send_signal` takes a descriptor this caller owns, a signal number, a null
    // `siginfo` pointer, which asks for the default one, and a zero flags word.
    let sent = unsafe {
        libc::syscall(
            libc::SYS_pidfd_send_signal,
            process.as_raw_fd(),
            signal,
            info,
            0,
        )
    };
    sent == 0
}

/// Waits until `until` for the process to exit and reaps it; returns whether it is now gone.
///
/// A process some other wait already collected counts as gone.
pub fn reap(process: &OwnedFd, until: Instant) -> bool {
    loop {
        if collect(process) {
            return true;
        }
        if !exited(process, until) {
            return false;
        }
    }
}

/// Waits until the process has exited or `until` passes, and returns whether it exited.
#[must_use]
pub fn exited(process: &OwnedFd, until: Instant) -> bool {
    loop {
        let Some(timeout) = millis_until(until) else {
            return false;
        };
        let mut entry = libc::pollfd {
            fd: process.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: `poll` reads and writes exactly the one `pollfd` the pointer names, which is a
        // live local, and the count passed is one.
        let ready = unsafe { libc::poll(&raw mut entry, 1, timeout) };
        if ready > 0 {
            return true;
        }
        if ready < 0 && io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
            // A failed wait is not an exit and not the deadline, so it is tried again, slowly
            // enough that a persistent failure cannot spin.
            thread::sleep(Duration::from_millis(1));
        }
    }
}

/// Reaps the process if it has exited, without blocking; `true` once nothing is left to reap.
fn collect(process: &OwnedFd) -> bool {
    let Ok(id) = libc::id_t::try_from(process.as_raw_fd()) else {
        return true;
    };
    // SAFETY: `siginfo_t` is plain data for which all-zero bytes are a valid value.
    let mut info: libc::siginfo_t = unsafe { mem::zeroed() };
    // SAFETY: `waitid` writes one `siginfo_t` through the pointer to the live local; `P_PIDFD`
    // selects exactly the process the descriptor names, and `WNOHANG` returns at once.
    let result = unsafe {
        libc::waitid(
            libc::P_PIDFD,
            id,
            &raw mut info,
            libc::WEXITED | libc::WNOHANG,
        )
    };
    if result != 0 {
        // Not a child any more: another wait collected it first.
        return io::Error::last_os_error().raw_os_error() != Some(libc::EINTR);
    }
    // SAFETY: `waitid` succeeded, so the kernel filled the fields this accessor reads; with
    // `WNOHANG` it leaves the zeroed process identifier in place when nothing has exited yet.
    unsafe { info.si_pid() != 0 }
}

/// Milliseconds until `until`, rounded up so the wait never ends before it; `None` once it
/// has passed.
fn millis_until(until: Instant) -> Option<libc::c_int> {
    let left = until.checked_duration_since(Instant::now())?;
    if left.is_zero() {
        return None;
    }
    let millis = left.as_micros().div_ceil(1_000);
    Some(libc::c_int::try_from(millis).unwrap_or(libc::c_int::MAX))
}
