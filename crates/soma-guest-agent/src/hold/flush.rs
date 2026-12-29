//! Writing the workload's files to its disks before a capture, within a limit.
//!
//! A disk may take any time to answer, so the writing runs in a thread of its own that nobody
//! has to wait for. One that is still at it when the next request comes is not joined by a
//! second: that request has the same disk in front of it and reports the time it was given.

#![allow(unsafe_code)]

use std::fs::File;
use std::io;
use std::mem::MaybeUninit;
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

/// One disk of the workload, and whether it ever refused a write.
///
/// The kernel reports a refused write once and then takes the data for written. It stays missing
/// on the disk, so every later answer has to say so too, also when the one that first heard of it
/// came after its limit and was read by nobody.
struct Disk(AtomicBool);

static HEAD: Disk = Disk(AtomicBool::new(false));
static VOLUME: Disk = Disk(AtomicBool::new(false));

impl Disk {
    fn written(&self, ask: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
        let answer = ask();
        if answer.is_err() {
            self.0.store(true, Ordering::Release);
        }
        if self.0.load(Ordering::Acquire) {
            return answer.and(Err(io::ErrorKind::Other.into()));
        }
        Ok(())
    }
}

/// Forgets what an earlier volume refused, now that one was mounted anew.
pub fn volume_mounted() {
    VOLUME.0.store(false, Ordering::Release);
}

/// Writes out every filesystem, and asks the disks that hold the workload's files how it went.
fn write_out() -> io::Result<()> {
    // `sync` reaches filesystems the workload mounted itself, but reports nothing.
    pid1::sync();
    disks_took_it(boot::head(), boot::VOLUME_MOUNT)
}

/// The head is asked itself and not through `/`: the root composed over it does not pass on that
/// a write was refused. A machine without a head has an immutable root and nothing to lose.
fn disks_took_it(head: Option<&File>, volume: &str) -> io::Result<()> {
    if let Some(head) = head {
        HEAD.written(|| sync(head).and_then(|()| still_writable(head)))?;
    }
    match File::open(volume) {
        Ok(volume) => VOLUME.written(|| sync(&volume)),
        // No volume was ever mounted here.
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

/// Refuses a filesystem that turned read-only, as the head does after an error in its journal: it
/// writes nothing any more and calls that a success.
fn still_writable(root: &File) -> io::Result<()> {
    let mut stat = MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: `fstatvfs` takes one live descriptor and writes one `statvfs` to the pointer.
    if unsafe { libc::fstatvfs(root.as_raw_fd(), stat.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the call succeeded, so it filled the structure.
    if unsafe { stat.assume_init() }.f_flag & libc::ST_RDONLY == 0 {
        Ok(())
    } else {
        Err(io::ErrorKind::ReadOnlyFilesystem.into())
    }
}

fn sync(root: &File) -> io::Result<()> {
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
    use std::os::unix::fs::OpenOptionsExt as _;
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

    #[test]
    fn a_disk_that_refused_a_write_is_not_called_written_later() {
        let disk = Disk(AtomicBool::new(false));
        disk.written(|| Ok(())).expect("nothing was refused");
        let refused = disk.written(|| Err(io::ErrorKind::StorageFull.into()));
        assert_eq!(
            refused.expect_err("refused").kind(),
            io::ErrorKind::StorageFull
        );
        // The kernel has told it once and answers as if all was well.
        disk.written(|| Ok(())).expect_err("the data is missing");
    }

    #[test]
    fn the_disk_under_the_root_is_asked_and_not_only_the_root() {
        // A descriptor of this kind refuses to be synchronized, unlike anything opened by path.
        let refusing = File::options()
            .read(true)
            .custom_flags(libc::O_PATH)
            .open("/proc")
            .expect("a descriptor");
        disks_took_it(None, "/nonexistent-volume").expect("no disk at all");
        disks_took_it(Some(&refusing), "/nonexistent-volume").expect_err("the head refused");
    }
}
