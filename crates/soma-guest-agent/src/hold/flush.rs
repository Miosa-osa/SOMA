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
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Instant;

use soma_guest::FlushOutcome;

use crate::pid1;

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

/// One disk that holds the workload's files.
pub struct Disk(Mutex<Option<Mounted>>);

struct Mounted {
    /// The root of the disk's own filesystem, open since the mount: a path can be covered by the
    /// workload, and the kernel tells of a refused write only a descriptor that was open before.
    /// None while the disk is being unmounted, or if it could not be opened.
    root: Option<File>,
    /// Whether the disk ever refused a write. The kernel reports that once and then takes the
    /// data for written. It stays missing, so every later answer has to say so too, also when
    /// the one that first heard of it came after its limit and was read by nobody.
    refused: bool,
}

/// The private head. It is asked itself and not through `/`: the root composed over it does not
/// pass on that a write was refused. A machine without one has an immutable root and nothing to
/// lose.
pub static HEAD: Disk = Disk::absent();
/// The volume, while one is mounted.
pub static VOLUME: Disk = Disk::absent();

impl Disk {
    const fn absent() -> Self {
        Self(Mutex::new(None))
    }

    fn state(&self) -> MutexGuard<'_, Option<Mounted>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Takes note of the disk that was just mounted at `path`.
    pub fn mounted(&self, path: &str) {
        *self.state() = Some(Mounted {
            root: File::open(path).ok(),
            refused: false,
        });
    }

    /// Runs `unmount` for the disk at `path` while nothing here keeps it busy.
    ///
    /// This waits for a flush that is writing this disk out, which the unmount would have to do
    /// in its place.
    pub fn unmount<E>(&self, path: &str, unmount: impl FnOnce() -> Result<(), E>) -> Result<(), E> {
        let mut state = self.state();
        if let Some(disk) = state.as_mut() {
            disk.root = None;
        }
        let unmounted = unmount();
        if unmounted.is_ok() {
            *state = None;
        } else if let Some(disk) = state.as_mut() {
            disk.root = File::open(path).ok();
        }
        unmounted
    }

    /// Writes the disk out, and says whether it took everything since it was mounted.
    fn written(&self) -> io::Result<()> {
        let mut state = self.state();
        let Some(disk) = state.as_mut() else {
            return Ok(());
        };
        let answer = match &disk.root {
            // An ext4 that shut itself down after an error writes nothing any more. `syncfs`
            // calls that a success, and only `fsync` refuses it.
            Some(root) => sync(root).and_then(|()| root.sync_all()),
            None => Err(io::ErrorKind::NotFound.into()),
        };
        disk.refused |= answer.is_err();
        if disk.refused {
            return answer.and(Err(io::ErrorKind::Other.into()));
        }
        Ok(())
    }
}

/// Writes out every filesystem, and asks the disks that hold the workload's files how it went.
fn write_out() -> io::Result<()> {
    // `sync` reaches filesystems the workload mounted itself, but reports nothing.
    pid1::sync();
    HEAD.written().and(VOLUME.written())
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
    use std::io::Read as _;
    use std::os::fd::OwnedFd;
    use std::os::unix::net::UnixStream;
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

    /// A filesystem that takes everything.
    const TAKES: &str = "/dev";
    /// One whose `syncfs` succeeds and whose `fsync` does not, like an ext4 after an error.
    const SHUT_DOWN: &str = "/proc";

    #[test]
    fn a_disk_that_shut_itself_down_is_not_called_written() {
        let disk = Disk::absent();
        disk.written().expect("no disk at all");
        disk.mounted(TAKES);
        disk.written().expect("nothing was refused");

        disk.mounted(SHUT_DOWN);
        sync(&File::open(SHUT_DOWN).expect("open")).expect("`syncfs` does not tell");
        disk.written().expect_err("it writes nothing any more");
    }

    #[test]
    fn a_disk_that_refused_a_write_is_not_called_written_later() {
        let disk = Disk::absent();
        disk.mounted(SHUT_DOWN);
        disk.written().expect_err("refused");
        // It answers as if all was well from now on, also after an unmount that did not work.
        disk.unmount(TAKES, || Err(())).expect_err("busy");
        disk.written().expect_err("the data is missing");

        disk.unmount(TAKES, || Ok::<_, ()>(())).expect("unmounted");
        disk.mounted(TAKES);
        disk.written().expect("another disk");
    }

    #[test]
    fn a_disk_is_not_kept_busy_while_it_is_unmounted() {
        let (root, mut other_end) = UnixStream::pair().expect("a pair");
        // A program that another test starts has a copy until it is executed.
        other_end
            .set_read_timeout(Some(Duration::from_secs(5)))
            .expect("a limit");
        let disk = Disk(Mutex::new(Some(Mounted {
            root: Some(OwnedFd::from(root).into()),
            refused: false,
        })));

        let refused = disk.unmount(TAKES, || {
            // The end of the stream: the descriptor is closed.
            assert_eq!(other_end.read(&mut [0]).expect("closed"), 0);
            Err("busy")
        });
        assert_eq!(refused, Err("busy"));
        disk.written().expect("asked again after the refusal");
    }
}
