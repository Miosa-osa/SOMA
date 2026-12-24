//! PID 1 duties: never exit, reap orphans, and turn any panic into a controlled poweroff.
//!
//! As init, the kernel ignores every signal with default disposition, so the agent installs no
//! terminal signal handlers and no shell.
//! Orphan reaping is explicit. Two threads do it: the one that runs commands and waits on the
//! agent's own children, and the power thread, which reaps while it ends the machine for a
//! request from inside the guest (`power::end`). What keeps a reap on either from racing a
//! wait is [`crate::held`], not the thread it runs on: a child the agent still waits on is
//! registered there, and the reap steps around it, because a `waitpid(-1)` that collected it
//! would take the exit status its owner is waiting for.
//!
//! The reap runs when a command ends and, through [`reap_due`], about once a second in every
//! wait the agent makes: for the next request, for a command's output, and for a command's
//! exit. An orphan that exits between commands, or during a long one, is therefore collected
//! within about [`REAP_INTERVAL`] instead of staying a zombie until the next command ends
//! (SOMA#214).

#![allow(unsafe_code)]

use std::panic;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use crate::{console, held};

const EXIT_NOT_PID1: i32 = 3;

/// Returns whether this process is the init process of the guest.
#[must_use]
pub fn is_pid1() -> bool {
    std::process::id() == 1
}

/// Installs the panic hook that reports a bounded diagnostic and powers the machine off.
pub fn install_panic_hook() {
    panic::set_hook(Box::new(|info| {
        let location = info.location().map_or_else(String::new, |location| {
            format!("{}:{}", location.file(), location.line())
        });
        let reason = info
            .payload()
            .downcast_ref::<&str>()
            .map(|message| (*message).to_owned())
            .or_else(|| info.payload().downcast_ref::<String>().cloned())
            .unwrap_or_default();
        console::report(&format!("panic at {location}: {reason}"));
        poweroff();
    }));
}

/// Schedules every dirty filesystem page for write-back.
pub fn sync() {
    // SAFETY: `sync` takes no arguments and only schedules dirty pages for write-back.
    unsafe { libc::sync() };
}

/// Flushes filesystems and stops the machine without ever returning.
///
/// The version 1 machine contract offers no ACPI and no paravirtual power-off, so a
/// `LINUX_REBOOT_CMD_POWER_OFF` request degrades to `halt`, which parks the vCPU inside KVM
/// with interrupts disabled and is invisible to the host. The contract boots with `reboot=k`,
/// so the restart command pulses the keyboard-controller reset line instead, which the VMM
/// observes as the orderly `Reset` exit; the machine is single-use and never actually restarts.
///
/// Outside PID 1 the process exits with a distinct code instead of rebooting the host.
pub fn poweroff() -> ! {
    sync();
    if is_pid1() {
        // SAFETY: `reboot` with `LINUX_REBOOT_CMD_RESTART` takes one integer command and
        // affects only this machine; it is only reached when this process is the guest init.
        unsafe { libc::reboot(libc::LINUX_REBOOT_CMD_RESTART) };
        loop {
            // SAFETY: `pause` has no preconditions and merely blocks until a signal arrives.
            unsafe { libc::pause() };
        }
    }
    std::process::exit(EXIT_NOT_PID1)
}

/// Reaps every already-exited orphan as PID 1 and returns the number reaped.
///
/// Any thread may call this. Every child of the agent that is still awaited must be registered
/// with [`crate::held`]: it is not an orphan and is left to its owner.
pub fn reap_orphans() -> usize {
    if !is_pid1() {
        return 0;
    }
    held::reap_others()
}

/// Longest an exited orphan stays unreaped while the agent waits, give or take one wait.
///
/// An exited process that nobody has reaped still answers `kill -0`, so a guest program that
/// watches a detached process that way sees it as running for exactly this long.
pub const REAP_INTERVAL: Duration = Duration::from_secs(1);

/// When the periodic reap last ran.
static LAST_REAP: Mutex<Pacer> = Mutex::new(Pacer::new(REAP_INTERVAL));

/// Reaps exited orphans if [`REAP_INTERVAL`] has passed since the last periodic reap.
///
/// Every wait the agent makes calls this, under the same rule as [`reap_orphans`]. Between two
/// due calls it costs one clock read, so a wait may call it on every pass.
pub fn reap_due() -> usize {
    if !is_pid1() {
        return 0;
    }
    let due = LAST_REAP
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .due(Instant::now());
    if due { held::reap_others() } else { 0 }
}

/// Lets work that is asked for on every pass of a loop run once per interval.
#[derive(Clone, Copy, Debug)]
pub struct Pacer {
    interval: Duration,
    last: Option<Instant>,
}

impl Pacer {
    #[must_use]
    pub const fn new(interval: Duration) -> Self {
        Self {
            interval,
            last: None,
        }
    }

    /// Whether the work is due at `now`; a due answer starts the next interval.
    pub fn due(&mut self, now: Instant) -> bool {
        let due = self
            .last
            .is_none_or(|last| now.saturating_duration_since(last) >= self.interval);
        if due {
            self.last = Some(now);
        }
        due
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_test_process_is_never_treated_as_init() {
        assert!(!is_pid1());
        assert_eq!(reap_orphans(), 0);
        assert_eq!(reap_due(), 0);
    }

    #[test]
    fn paced_work_is_due_at_once_and_then_once_per_interval() {
        let start = Instant::now();
        let mut pacer = Pacer::new(REAP_INTERVAL);
        assert!(pacer.due(start));
        assert!(!pacer.due(start + REAP_INTERVAL / 2));
        assert!(pacer.due(start + REAP_INTERVAL));
        assert!(!pacer.due(start + REAP_INTERVAL + REAP_INTERVAL / 2));
        assert!(pacer.due(start + REAP_INTERVAL * 3));
    }
}
