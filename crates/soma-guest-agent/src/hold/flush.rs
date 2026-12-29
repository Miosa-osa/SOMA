//! Writing the workload's files to its disks before a capture, within a limit.
//!
//! A disk may take any time to answer, so the writing runs in a thread of its own that nobody
//! has to wait for. One that is still at it when the next request comes is not joined by a
//! second: that request has the same disk in front of it and reports the time it was given.

#![allow(unsafe_code)]

use std::fs::File;
use std::io;
use std::os::fd::AsRawFd as _;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::thread;
use std::time::Instant;

use soma_guest::FlushOutcome;

use crate::{boot, pid1};

/// Whether a flush is still being worked on.
static WRITING: AtomicBool = AtomicBool::new(false);

/// Writes out everything written until now, and says whether that was done by `until`.
pub(super) fn before(until: Instant) -> FlushOutcome {
    within(until, &WRITING, write_out)
}

fn within(
    until: Instant,
    writing: &'static AtomicBool,
    write_out: impl FnOnce() -> io::Result<()> + Send + 'static,
) -> FlushOutcome {
    if writing.swap(true, Ordering::AcqRel) {
        return FlushOutcome::TimedOut;
    }
    let (done, finished) = channel();
    let started = thread::Builder::new()
        .name("flush".to_owned())
        .spawn(move || {
            let written = write_out();
            writing.store(false, Ordering::Release);
            let _ = done.send(written);
        });
    if started.is_err() {
        writing.store(false, Ordering::Release);
        return FlushOutcome::Failed;
    }
    loop {
        let left = until.saturating_duration_since(Instant::now());
        match finished.recv_timeout(left.min(pid1::REAP_INTERVAL)) {
            Ok(Ok(())) => return FlushOutcome::Written,
            Ok(Err(_)) | Err(RecvTimeoutError::Disconnected) => return FlushOutcome::Failed,
            Err(RecvTimeoutError::Timeout) if left.is_zero() => return FlushOutcome::TimedOut,
            Err(RecvTimeoutError::Timeout) => {
                pid1::reap_due();
            }
        }
    }
}

/// Writes out every filesystem, and asks the two that hold the workload's files how it went.
fn write_out() -> io::Result<()> {
    // `sync` reaches filesystems the workload mounted itself, but reports nothing.
    pid1::sync();
    written("/")?;
    match written(boot::VOLUME_MOUNT) {
        // No volume was ever mounted here.
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        written => written,
    }
}

fn written(path: &str) -> io::Result<()> {
    let root = File::open(path)?;
    // SAFETY: `syncfs` takes one live descriptor and touches no memory of this process.
    if unsafe { libc::syncfs(root.as_raw_fd()) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn a_disk_that_does_not_answer_costs_the_limit_and_the_next_request_nothing() {
        static WRITING: AtomicBool = AtomicBool::new(false);
        let (answer, disk) = channel::<()>();
        let begun = Instant::now();
        let limit = Duration::from_millis(50);

        let outcome = within(begun + limit, &WRITING, move || {
            let _ = disk.recv();
            Ok(())
        });
        assert_eq!(outcome, FlushOutcome::TimedOut);
        assert!(begun.elapsed() >= limit);
        // The first is still at it, so the second starts nothing.
        let second = within(Instant::now() + limit, &WRITING, || unreachable!());
        assert_eq!(second, FlushOutcome::TimedOut);

        drop(answer);
        let until = Instant::now() + Duration::from_secs(20);
        while WRITING.load(Ordering::Acquire) {
            assert!(Instant::now() < until, "the disk has answered");
            thread::sleep(Duration::from_millis(1));
        }
        let refused = within(until, &WRITING, || Err(io::ErrorKind::StorageFull.into()));
        assert_eq!(refused, FlushOutcome::Failed);
        assert_eq!(within(until, &WRITING, || Ok(())), FlushOutcome::Written);
    }
}
