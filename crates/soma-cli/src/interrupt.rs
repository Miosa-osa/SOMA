//! Ctrl-C and a termination request during a one-shot run, which end it through its own cleanup.

#[cfg(unix)]
use std::sync::atomic::AtomicU64;
use std::sync::atomic::{AtomicI32, Ordering};

use crate::exit::ProcessExit;

static SIGNAL: AtomicI32 = AtomicI32::new(0);
/// When the first request came, in milliseconds of the monotonic clock, or zero before one.
#[cfg(unix)]
static FIRST_AT_MS: AtomicU64 = AtomicU64::new(0);

/// How long after the first signal the cleanup is left alone, whatever else arrives. It is a call
/// under way and the removal after it, each of which the backend gives up on within a minute.
#[cfg(unix)]
const CLEANUP_MS: u64 = 120_000;

/// How the run ends when a signal asked it to, or `None` when none did.
pub fn exit() -> Option<ProcessExit> {
    match SIGNAL.load(Ordering::Acquire) {
        0 => None,
        #[cfg(unix)]
        libc::SIGTERM => Some(ProcessExit::Terminated),
        _ => Some(ProcessExit::Interrupted),
    }
}

/// Turns the first interrupt or termination request into an early end of the run.
///
/// Another one changes nothing while the cleanup may still run, so that an impatient caller or a
/// wrapper that signals twice leaves no container behind. After [`CLEANUP_MS`] it ends the process
/// at once, for a run that hangs.
/// A signal the caller had this process ignore, as a shell does for a command its script leaves in
/// the background, stays ignored.
#[cfg(unix)]
#[allow(
    unsafe_code,
    reason = "installing a signal handler has no safe interface"
)]
pub fn watch() {
    soma_local::interrupt::watch();
    for signal in [libc::SIGINT, libc::SIGTERM] {
        // SAFETY: a zeroed `sigaction` is a valid empty action, and the handler is a plain
        // `extern "C"` function that only touches atomics, reads the clock and calls `_exit`, all
        // of which are async-signal-safe. `action` and `inherited` are initialized and outlive
        // their calls.
        unsafe {
            let mut inherited: libc::sigaction = std::mem::zeroed();
            if libc::sigaction(signal, std::ptr::null(), &raw mut inherited) == 0
                && inherited.sa_sigaction == libc::SIG_IGN
            {
                continue;
            }
            let mut action: libc::sigaction = std::mem::zeroed();
            let handler: extern "C" fn(libc::c_int) = on_signal;
            action.sa_sigaction = handler as usize;
            action.sa_flags = libc::SA_RESTART;
            // One that cannot be installed leaves the signal ending the process, as before.
            libc::sigaction(signal, &raw const action, std::ptr::null_mut());
        }
    }
}

#[cfg(not(unix))]
pub const fn watch() {}

#[cfg(unix)]
#[allow(
    unsafe_code,
    reason = "a handler may only leave through the async-signal-safe exit"
)]
extern "C" fn on_signal(signal: libc::c_int) {
    let now_ms = monotonic_ms();
    match FIRST_AT_MS.compare_exchange(0, now_ms, Ordering::AcqRel, Ordering::Acquire) {
        Ok(_) => {
            SIGNAL.store(signal, Ordering::Release);
            soma_local::interrupt::raise();
        }
        Err(first_ms) if now_ms.saturating_sub(first_ms) < CLEANUP_MS => {}
        // SAFETY: `_exit` is async-signal-safe, takes any status, and does not return.
        Err(_) => unsafe { libc::_exit(128 + signal) },
    }
}

/// Never zero, which stands for no request yet.
#[cfg(unix)]
#[allow(
    unsafe_code,
    reason = "a handler may only read the clock through the async-signal-safe call"
)]
fn monotonic_ms() -> u64 {
    let mut now = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `clock_gettime` is async-signal-safe, and `now` is a valid place for its answer.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &raw mut now) };
    let seconds = u64::try_from(now.tv_sec).unwrap_or(0);
    let millis = u64::try_from(now.tv_nsec / 1_000_000).unwrap_or(0);
    (seconds * 1_000 + millis).max(1)
}
