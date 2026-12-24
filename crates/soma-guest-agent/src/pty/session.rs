//! One live terminal session: the master end, the shell under it, and the bytes between them.
//!
//! Nothing here queues. A read waits for the first byte and then takes at most one bounded chunk
//! into one buffer sized for exactly that, so a program that prints without end costs the agent
//! the same fixed memory as one that prints nothing. The caller's own reads are what pace it.
//!
//! The master is nonblocking, so the wait is a `poll` the caller sized rather than a read that
//! could sit past every deadline the session has.
//!
//! The shell is signalled and collected through a process descriptor, and it is registered with
//! [`crate::held`] so that only this session collects it. The agent reaps as init at the end of
//! every command; a shell that had exited while its jobs kept the terminal open would be
//! collected there, its number would pass to whoever was started next, and the jobs, which are
//! found by that number, could no longer be told from strangers when the session is closed.

#![allow(unsafe_code)]

use std::collections::BTreeSet;
use std::fs::File;
use std::io::{ErrorKind, Read as _, Write as _};
use std::os::fd::{AsRawFd as _, OwnedFd, RawFd};
use std::thread;
use std::time::{Duration, Instant};

use soma_guest::{MAX_PTY_CHUNK_BYTES, PtyFailure, PtyOutcome, PtySize};

use crate::processes::{self, Process};
use crate::{descendants, held, pid1, pidfd};

use super::device;

/// Longest a close spends ending the jobs of the session, and longest a drop waits for the
/// killed shell to be reapable. Both sit far inside the budget the host gives a terminal request.
const TEARDOWN_BUDGET: Duration = Duration::from_millis(500);
const TEARDOWN_POLL: Duration = Duration::from_millis(1);

/// One open pseudo-terminal and the shell running on it.
pub(super) struct Session {
    master: File,
    /// The shell's identifier, which is also the session's. It is only ever used to recognise
    /// members of the session, and only while `shell` shows the shell has not been reaped.
    sid: i32,
    shell: OwnedFd,
    /// Keeps the init-wide reap away from the shell, so the number above stays the session's
    /// until this session collects the shell itself. Released after that, as the last field.
    _held: held::Hold,
}

impl Session {
    /// Allocates the pair, spawns the shell as its session leader, and keeps the master.
    ///
    /// The slave is dropped as soon as the child holds it. While the agent still had a copy the
    /// terminal could never reach its end, because the kernel reports that only once no process
    /// has the slave open, and a caller draining output would wait for a flag that never came.
    pub(super) fn open(size: PtySize) -> Result<Self, ()> {
        let pair = device::open(size).map_err(|_| ())?;
        let mut child = device::spawn(&pair.slave).map_err(|_| ())?;
        drop(pair.slave);
        // The child was spawned a moment ago and nothing has reaped it, so the descriptor names
        // it. A shell that cannot be held this way is not kept at all.
        let held = i32::try_from(child.id()).ok().zip(pidfd::open(child.id()));
        let Some((session, shell)) = held else {
            let _ = child.kill();
            let _ = child.wait();
            return Err(());
        };
        set_nonblocking(pair.master.as_raw_fd());
        Ok(Self {
            master: pair.master,
            sid: session,
            shell,
            _held: held::hold(session),
        })
    }

    /// Writes what was typed, and reports how much of it the terminal took.
    ///
    /// A short write is an answer rather than a failure: the terminal's input buffer is finite,
    /// and a caller that pasted more than fits sends the rest on its next request.
    pub(super) fn write(&mut self, bytes: &[u8]) -> PtyOutcome {
        match self.master.write(bytes) {
            Ok(written) => PtyOutcome::Wrote {
                bytes: u32::try_from(written).unwrap_or(u32::MAX),
            },
            Err(error) if error.kind() == ErrorKind::WouldBlock => PtyOutcome::Wrote { bytes: 0 },
            Err(_) => PtyOutcome::Failed(PtyFailure::Failed),
        }
    }

    /// Waits up to `wait_millis` for the first byte and answers with one bounded chunk.
    ///
    /// An empty chunk with the end flag clear means nothing arrived within the wait, which is
    /// the ordinary state of a terminal sitting at a prompt. The end flag is set only once the
    /// shell has exited and its remaining output has been handed over, because the kernel keeps
    /// answering reads from the terminal's buffer after the last writer is gone and only then
    /// reports the hang-up.
    pub(super) fn read(&mut self, wait_millis: u32) -> PtyOutcome {
        if !ready(self.master.as_raw_fd(), wait_millis) {
            return PtyOutcome::Output {
                bytes: Box::default(),
                end: false,
            };
        }
        let mut buffer = vec![0_u8; MAX_PTY_CHUNK_BYTES];
        match self.master.read(&mut buffer) {
            Ok(0) => ended(),
            Ok(count) => {
                buffer.truncate(count);
                PtyOutcome::Output {
                    bytes: buffer.into_boxed_slice(),
                    end: false,
                }
            }
            Err(error)
                if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) =>
            {
                PtyOutcome::Output {
                    bytes: Box::default(),
                    end: false,
                }
            }
            // Every other error on a master end means the last process holding the slave is
            // gone, which the kernel reports as `EIO` rather than as an end of file.
            Err(_) => ended(),
        }
    }

    /// Tells the terminal its new dimensions, which delivers `SIGWINCH` to the session.
    pub(super) fn resize(&mut self, size: PtySize) -> PtyOutcome {
        match device::set_size(&self.master, size) {
            Ok(()) => PtyOutcome::Resized(size),
            Err(_) => PtyOutcome::Failed(PtyFailure::Failed),
        }
    }

    /// Ends the session and everything running under it.
    ///
    /// An interactive shell puts every job in a process group of its own, so killing the shell's
    /// group reaches the shell and nothing else. What the jobs share is the session, so every
    /// process in it is killed, and the table is read again until none is left, because a job
    /// can fork between the reading and the signal (see [`members`]).
    ///
    /// Members are found by the session's number, which is the shell's. That number is the
    /// shell's for exactly as long as the shell is unreaped, and the session holds the shell
    /// unreaped, exited or not, so the jobs of a shell that left before them are still found.
    /// The one wait that overrides the hold is the sweep before a shutdown or a capture, which
    /// kills every process in the guest; after it the signal below reaches nothing and the
    /// search ends before it starts, which is right, because the number may be a stranger's.
    pub(super) fn end(self) {
        let until = Instant::now() + TEARDOWN_BUDGET;
        let mut gone = BTreeSet::new();
        while pidfd::signal(&self.shell, libc::SIGKILL) {
            let listed = descendants::other_pids();
            let Some(members) = members(self.sid, listed, &processes::row, &mut gone) else {
                break;
            };
            for pid in members {
                kill(pid);
            }
            if Instant::now() >= until {
                break;
            }
            thread::sleep(TEARDOWN_POLL);
        }
        // Dropping the session reaps the shell; as init, the jobs are orphans to collect too.
        drop(self);
        pid1::reap_orphans();
    }
}

/// The running members of `session` among the `listed` processes, or `None` when there is none
/// and nothing suggests that another reading would find one.
///
/// A job that ends between the listing and its own reading may have left a child the listing
/// does not name. So the first time a process has no row, or is a member that has exited, the
/// table is worth reading again; `gone` holds those already counted, since a kernel thread never
/// has a row and an exited job keeps its own until init collects it.
fn members(
    session: i32,
    listed: Vec<i32>,
    row: &dyn Fn(i32) -> Option<Process>,
    gone: &mut BTreeSet<i32>,
) -> Option<Vec<i32>> {
    let mut running = Vec::new();
    let mut again = false;
    for pid in listed {
        match row(pid) {
            Some(process) if process.session != session => {}
            Some(process) if !process.zombie => running.push(pid),
            _ => again |= gone.insert(pid),
        }
    }
    (again || !running.is_empty()).then_some(running)
}

/// Reports the one end of a stream.
///
/// The terminal reaches its end once no process holds the slave, so there is nothing left to
/// stop here; the slot forgets the session on this answer, and that drop collects the shell.
fn ended() -> PtyOutcome {
    PtyOutcome::Output {
        bytes: Box::default(),
        end: true,
    }
}

/// A session that goes away for any reason takes its shell with it and leaves no zombie.
///
/// Closing the master hangs the terminal up, which is what tells the jobs; only a close asked
/// for by the caller kills them (see [`Session::end`]), so a suspended Instance keeps the
/// processes a caller left running in its terminal.
impl Drop for Session {
    fn drop(&mut self) {
        pidfd::signal(&self.shell, libc::SIGKILL);
        pidfd::reap(&self.shell, Instant::now() + TEARDOWN_BUDGET);
    }
}

fn kill(pid: i32) {
    // SAFETY: `kill` with a positive identifier has no memory preconditions; the identifier is
    // a member of this session read from `/proc` while the session's leader was unreaped.
    unsafe { libc::kill(pid, libc::SIGKILL) };
}

/// Waits for the terminal to have something to say, for at most the caller's bounded wait.
///
/// The wait is taken in slices of [`pid1::REAP_INTERVAL`] with the periodic reap between them.
/// A caller may long-poll a quiet terminal back to back for as long as the wire allows one read
/// to wait, and then this is the only wait the agent ever makes; taken in one piece it would
/// leave an exited orphan a zombie for that whole time. The shell is held, so the reap steps
/// around it.
fn ready(fd: RawFd, wait_millis: u32) -> bool {
    let until = Instant::now() + Duration::from_millis(u64::from(wait_millis));
    loop {
        let slice = until
            .saturating_duration_since(Instant::now())
            .min(pid1::REAP_INTERVAL);
        // Rounded up, so the last fraction of a millisecond is one wait and not a spin.
        let timeout =
            libc::c_int::try_from(slice.as_nanos().div_ceil(1_000_000)).unwrap_or(libc::c_int::MAX);
        let mut poller = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: the pointer and count describe exactly one live `pollfd` holding a descriptor
        // this session owns for the duration of the call.
        let ready = unsafe { libc::poll(&raw mut poller, 1, timeout) };
        // A hang-up is readable news: the buffered output still has to be drained before the
        // end of the stream can be reported, and only a read can tell those two apart.
        if ready > 0 {
            return true;
        }
        let interrupted = std::io::Error::last_os_error().kind() == ErrorKind::Interrupted;
        if (ready < 0 && !interrupted) || Instant::now() >= until {
            return false;
        }
        pid1::reap_due();
    }
}

fn set_nonblocking(fd: RawFd) {
    // SAFETY: `fcntl` with `F_SETFL` takes one integer flag word and only changes the file
    // status flags of the descriptor this session owns.
    unsafe { libc::fcntl(fd, libc::F_SETFL, libc::O_NONBLOCK) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_job_that_ended_under_a_reading_is_worth_one_more_and_its_child_is_then_found() {
        let row = |pid| {
            let (session, zombie) = match pid {
                30 => (30, true),
                41 => (30, false),
                50 => (50, false),
                _ => return None,
            };
            Some(Process {
                pid,
                parent: 1,
                group: pid,
                session,
                started: 1,
                zombie,
            })
        };
        let mut gone = BTreeSet::new();
        let mut read = |listed: &[i32]| members(30, listed.to_vec(), &row, &mut gone);

        // 40 forked 41 and exited after it was listed; 30 is the exited shell.
        assert_eq!(read(&[30, 40, 50]), Some(vec![]));
        assert_eq!(read(&[30, 41, 50]), Some(vec![41]));
        // What was counted once, and a stranger, ask for no further reading.
        assert_eq!(read(&[30, 40, 50]), None);
    }
}
