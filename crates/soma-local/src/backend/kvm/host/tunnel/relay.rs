//! Moves the bytes of one tunnel between its caller and its guest, on one thread.
//!
//! Each direction ends by itself: the end of what one side sends is passed to the other as the
//! end of a write side, and the answer still comes back. The relay is over when both directions
//! are, or shortly after the caller is gone, whatever the guest does. No call here waits on one
//! socket alone, so neither end can hold the thread by not reading.
//!
//! A guest's connection is not closed while the guest may still send: closing a socket with bytes
//! unread, or sending to a closed one, resets the connection, and the kernel then throws away what
//! it had yet to deliver. What a guest sends once nobody can receive it is read and dropped.

use std::{
    ops::Range,
    os::fd::{AsFd, BorrowedFd},
    time::{Duration, Instant},
};

use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    io::Errno,
    net::{RecvFlags, SendFlags, Shutdown, recv, send, shutdown},
};

const CHUNK: usize = 16 * 1024;
/// What poll reports, asked for or not, of a socket that can carry nothing more: one closed or
/// shut down both ways, or reset. A side that only stopped sending is not reported this way.
const GONE: PollFlags = PollFlags::HUP.union(PollFlags::ERR).union(PollFlags::NVAL);

/// One of the two sockets as the next wait sees it.
struct End<'a> {
    socket: BorrowedFd<'a>,
    gone: bool,
    wants: PollFlags,
}

/// Relays until both directions ended, or until `drain` after `caller` was gone.
///
/// A tunnel that is open and silent is its caller's to end, by closing its end. `moved` is called
/// each time bytes were read to be passed on.
pub(super) fn relay(caller: impl AsFd, guest: impl AsFd, drain: Duration, moved: impl Fn()) {
    let end = |socket| End {
        socket,
        gone: false,
        wants: PollFlags::empty(),
    };
    let (mut caller, mut guest) = (end(caller.as_fd()), end(guest.as_fd()));
    let (mut up, mut down) = (Direction::new(), Direction::new());
    let mut deadline: Option<Instant> = None;
    while !(up.over && down.over) {
        let left = deadline.map(|at| at.saturating_duration_since(Instant::now()));
        if left.is_some_and(|left| left.is_zero()) {
            return;
        }
        caller.wants = up.wants_read() | down.wants_write();
        guest.wants = down.wants_read() | up.wants_write();
        let Some([from_caller, from_guest]) = wait([&caller, &guest], left) else {
            return;
        };
        if !caller.gone && from_caller.intersects(GONE) {
            // Nothing more can reach it. What it sent before it went is still the guest's, so the
            // relay stays until the guest has ended its side too, or `drain` passed.
            caller.gone = true;
            down.drop_the_rest();
            deadline = Some(Instant::now() + drain);
        }
        if from_guest.intersects(GONE) {
            // The same for the guest, whose last bytes are the caller's for as long as it stays.
            guest.gone = true;
            up.over = true;
        }
        if !from_caller.is_empty() {
            up.read(caller.socket, guest.socket, &moved);
        }
        if !from_guest.is_empty() {
            down.read(guest.socket, caller.socket, &moved);
        }
        up.write(guest.socket);
        down.write(caller.socket);
    }
}

/// Waits until an end can do what is wanted of it or is gone, or until `left` passed, and answers
/// what each reported. `None` when waiting itself failed.
///
/// An end known to be gone reports that at once every time, so it is asked only for something.
fn wait(ends: [&End<'_>; 2], left: Option<Duration>) -> Option<[PollFlags; 2]> {
    let left = left.map(Timespec::try_from).transpose().ok()?;
    let is_asked = |end: &End<'_>| !end.gone || !end.wants.is_empty();
    let mut asked: Vec<_> = ends
        .iter()
        .filter(|end| is_asked(end))
        .map(|end| PollFd::from_borrowed_fd(end.socket, end.wants))
        .collect();
    match poll(&mut asked, left.as_ref()) {
        Ok(_) => {}
        Err(Errno::INTR) => return Some([PollFlags::empty(); 2]),
        Err(_) => return None,
    }
    let mut heard = asked.iter().map(PollFd::revents);
    Some(ends.map(|end| {
        if is_asked(end) {
            heard.next().unwrap_or(PollFlags::empty())
        } else {
            PollFlags::empty()
        }
    }))
}

/// The bytes on their way from one end to the other.
///
/// More is read only when all that was read is written, so nothing is held when a source ends.
struct Direction {
    buffer: Vec<u8>,
    held: Range<usize>,
    /// The sink takes nothing more, so what the source still sends is read and dropped.
    dropping: bool,
    over: bool,
}

impl Direction {
    fn new() -> Self {
        Self {
            buffer: vec![0; CHUNK],
            held: 0..0,
            dropping: false,
            over: false,
        }
    }

    fn drop_the_rest(&mut self) {
        self.dropping = true;
        self.held = 0..0;
    }

    fn wants_read(&self) -> PollFlags {
        if self.over || !self.held.is_empty() {
            PollFlags::empty()
        } else {
            PollFlags::IN
        }
    }

    fn wants_write(&self) -> PollFlags {
        if self.over || self.held.is_empty() {
            PollFlags::empty()
        } else {
            PollFlags::OUT
        }
    }

    /// Reads once if there is room, and passes the end of `from` on to `to`.
    fn read(&mut self, from: BorrowedFd<'_>, to: BorrowedFd<'_>, moved: impl Fn()) {
        if self.wants_read().is_empty() {
            return;
        }
        match recv(from, self.buffer.as_mut_slice(), RecvFlags::DONTWAIT) {
            Ok((count, _)) if count > 0 => {
                if !self.dropping {
                    self.held = 0..count;
                    moved();
                }
            }
            Err(Errno::AGAIN | Errno::INTR) => {}
            Ok(_) | Err(_) => {
                self.over = true;
                let _ignored = shutdown(to, Shutdown::Write);
            }
        }
    }

    /// Writes what `to` takes without waiting.
    fn write(&mut self, to: BorrowedFd<'_>) {
        if self.wants_write().is_empty() {
            return;
        }
        let bytes = self.buffer.get(self.held.clone()).unwrap_or_default();
        match send(to, bytes, SendFlags::DONTWAIT | SendFlags::NOSIGNAL) {
            Ok(count) => self.held.start += count,
            Err(Errno::AGAIN | Errno::INTR) => {}
            Err(_) => self.drop_the_rest(),
        }
    }
}

#[cfg(test)]
mod tests;
