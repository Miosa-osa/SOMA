//! Children of init that some part of the agent still holds, and the reap that leaves them be.
//!
//! As init the agent collects every orphan in the guest, and it has no way to ask the kernel
//! for "any child but this one". A child that is collected gives up its number, and with it its
//! session and group numbers, to whoever is started next. An owner that finds its processes by
//! one of those numbers (a terminal finds its jobs by the session its shell leads) therefore
//! registers the child here, and the init-wide reap steps around it until the owner lets go
//! and collects the child itself.

#![allow(unsafe_code)]

use std::mem;
use std::sync::{Mutex, PoisonError};

use crate::processes::{self, Process};

static HELD: Mutex<Vec<i32>> = Mutex::new(Vec::new());

/// Keeps one child out of the init-wide reap for as long as it lives.
pub struct Hold(i32);

/// Registers `pid`, a child the caller has not reaped, as the caller's to collect.
pub fn hold(pid: i32) -> Hold {
    HELD.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(pid);
    Hold(pid)
}

impl Drop for Hold {
    fn drop(&mut self) {
        let mut held = HELD.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(index) = held.iter().position(|pid| *pid == self.0) {
            held.swap_remove(index);
        }
    }
}

/// Whether `pid` is held right now.
#[cfg(test)]
pub fn holds(pid: i32) -> bool {
    held().contains(&pid)
}

/// The children held right now.
pub fn held() -> Vec<i32> {
    HELD.lock().unwrap_or_else(PoisonError::into_inner).clone()
}

/// Reaps every child that has exited and is not held, without blocking, and returns the count.
///
/// Callers are init, on either of its two threads that reap (see [`crate::pid1`]): the one that
/// runs commands and waits on them, and the power thread once the guest has asked to end the
/// machine. What was held when the call began is left alone. A child the first thread starts
/// while the power thread is in here can be collected from under it, which costs that command
/// its exit status on a machine that is already being ended.
///
/// With nothing held this is the plain wait for any child. Otherwise each exited child is
/// looked at before it is collected, and once the kernel offers a held one, which it would
/// then offer forever, the rest are found in the process table instead.
pub fn reap_others() -> usize {
    let held = held();
    let mut reaped = 0;
    loop {
        let next = if held.is_empty() { -1 } else { peek() };
        if next == 0 {
            return reaped;
        }
        if held.contains(&next) {
            return reaped + reap_listed(&processes::table());
        }
        if !collect(next) {
            return reaped;
        }
        reaped += 1;
    }
}

/// Reaps the rows that are exited children of this process and not held; returns the count.
///
/// Each is collected by its own number, which names the row until this process reaps it. Where
/// the other reaping thread got there first the wait finds no child and collects nothing, unless
/// the number has already gone to a new child that has exited too: that one is then collected,
/// under the same terms as in [`reap_others`].
pub fn reap_listed(rows: &[Process]) -> usize {
    let held = held();
    let own = i32::try_from(std::process::id()).unwrap_or(0);
    rows.iter()
        .filter(|row| row.zombie && row.parent == own && !held.contains(&row.pid))
        .filter(|row| collect(row.pid))
        .count()
}

/// The identifier of one exited child, left unreaped, or zero when there is none.
fn peek() -> libc::pid_t {
    // SAFETY: `siginfo_t` is plain data for which all-zero bytes are a valid value.
    let mut info: libc::siginfo_t = unsafe { mem::zeroed() };
    let options = libc::WEXITED | libc::WNOHANG | libc::WNOWAIT;
    // SAFETY: `waitid` writes one `siginfo_t` through the pointer to the live local; with
    // `WNOHANG` it returns at once and with `WNOWAIT` it leaves the child as it found it.
    if unsafe { libc::waitid(libc::P_ALL, 0, &raw mut info, options) } != 0 {
        return 0;
    }
    // SAFETY: `waitid` succeeded, so the kernel filled the fields this accessor reads; it
    // leaves the zeroed process identifier in place when no child has exited.
    unsafe { info.si_pid() }
}

/// Collects `selector` as `waitpid` reads it, without blocking; whether a child was reaped.
fn collect(selector: libc::pid_t) -> bool {
    let mut status = 0;
    // SAFETY: `waitpid` writes one integer into the valid local and never blocks with
    // `WNOHANG`; it collects only children of this process and fails without effect when the
    // selector names none.
    unsafe { libc::waitpid(selector, &raw mut status, libc::WNOHANG) > 0 }
}

#[cfg(test)]
mod tests {
    use std::process::Command;
    use std::time::{Duration, Instant};

    use super::*;

    /// The one row for `pid` once it has exited, or none once it has been collected; a test
    /// never lists another test's children.
    fn exited_row(pid: i32) -> Vec<Process> {
        let until = Instant::now() + Duration::from_secs(10);
        loop {
            let row = std::fs::read_to_string(format!("/proc/{pid}/stat"))
                .ok()
                .and_then(|stat| processes::parse(pid, &stat));
            if row.is_none_or(|row| row.zombie) || Instant::now() >= until {
                return row.into_iter().collect();
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn a_held_child_is_left_for_its_owner_and_collected_once_released() {
        // The test stands in for init, which collects by process identifier, so the handle is
        // forgotten and the child is reaped through `reap_listed` below.
        let child = Command::new("/bin/true").spawn().expect("a child");
        let pid = i32::try_from(child.id()).expect("a process identifier");
        std::mem::forget(child);
        let hold = hold(pid);
        let rows = exited_row(pid);

        assert_eq!(reap_listed(&rows), 0, "a held child was collected");
        assert!(
            exited_row(pid).first().is_some_and(|row| row.zombie),
            "the held child kept its number"
        );

        drop(hold);
        assert_eq!(reap_listed(&rows), 1, "a released child was not collected");
        assert!(exited_row(pid).is_empty());
    }

    #[test]
    fn the_reap_of_every_child_steps_around_a_held_one_until_it_is_released() {
        // The reap waits for any child, so it runs where the only children are this test's.
        if !crate::alone::alone(
            "held::tests::the_reap_of_every_child_steps_around_a_held_one_until_it_is_released",
        ) {
            return;
        }
        let exited = || {
            let child = Command::new("/bin/true").spawn().expect("a child");
            let pid = i32::try_from(child.id()).expect("a process identifier");
            // Collected by the reap under test, as init collects an orphan.
            std::mem::forget(child);
            assert!(exited_row(pid).first().is_some_and(|row| row.zombie));
            pid
        };
        let (kept, other) = (exited(), exited());
        let hold = hold(kept);

        assert_eq!(
            reap_others(),
            1,
            "exactly the child nobody holds is collected"
        );
        assert!(exited_row(other).is_empty(), "the other child was left");
        assert!(
            exited_row(kept).first().is_some_and(|row| row.zombie),
            "the held child was collected from under its owner"
        );
        assert_eq!(reap_others(), 0, "a held child is never collected");

        drop(hold);
        assert_eq!(reap_others(), 1, "a released child was not collected");
        assert!(exited_row(kept).is_empty());
    }
}
