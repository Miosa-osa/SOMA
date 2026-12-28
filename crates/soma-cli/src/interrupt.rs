//! Ctrl-C and a termination request during a one-shot run, which end it through its own cleanup.

use std::sync::atomic::{AtomicI32, Ordering};

use crate::exit::ProcessExit;

static SIGNAL: AtomicI32 = AtomicI32::new(0);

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
/// A second one ends the process at once, as it would have without this, for a caller who does
/// not want to wait for the cleanup. A signal the caller had this process ignore, as a shell does
/// for a command its script leaves in the background, stays ignored.
#[cfg(unix)]
#[allow(
    unsafe_code,
    reason = "installing a signal handler has no safe interface"
)]
pub fn watch() {
    soma_local::interrupt::watch();
    for signal in [libc::SIGINT, libc::SIGTERM] {
        // SAFETY: a zeroed `sigaction` is a valid empty action, and the handler is a plain
        // `extern "C"` function that only touches atomics and calls `_exit`, both of which are
        // async-signal-safe. `action` and `inherited` are initialized and outlive their calls.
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
    if SIGNAL.swap(signal, Ordering::AcqRel) != 0 {
        // SAFETY: `_exit` is async-signal-safe, takes any status, and does not return.
        unsafe { libc::_exit(128 + signal) }
    }
    soma_local::interrupt::raise();
}
