//! Bounded diagnostic output to the guest console.
//!
//! Diagnostics never contain secrets, launch material, peer bytes, or command output.
//! Every line is truncated to a fixed length so a failure path cannot flood the console.
//!
//! Any process in the guest can hold the console: a tenant that floods it owns the terminal's
//! write lock and its buffer. The agent therefore never blocks in a console write. It tries for a
//! bounded time and then gives the rest of the line up, because the control path must answer
//! whether or not anyone reads the diagnostics (ADR 0081).

#![allow(unsafe_code)]

use std::fs::{File, OpenOptions};
use std::io::{self, ErrorKind, Write};
use std::os::fd::AsRawFd as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::time::{Duration, Instant};

const CONSOLE_PATH: &str = "/dev/console";
const PREFIX: &str = "soma-guest-agent: ";
const MAX_LINE_BYTES: usize = 240;
/// How long a diagnostic line may hold the agent up. After a launch, a resume or a reconnect the
/// line follows the answer to the host, so the wait delays the first request the agent serves.
const DIAGNOSTIC_WAIT: Duration = Duration::from_millis(100);
/// How long a line the host acts on may take. No tenant process runs when one is written.
const HOST_LINE_WAIT: Duration = Duration::from_secs(5);
/// Between two tries. A terminal polls as writable while another writer holds its lock.
const RETRY: Duration = Duration::from_millis(1);

/// Writes one bounded diagnostic line, ignoring every write failure.
pub fn report(message: &str) {
    write(CONSOLE_PATH, &bounded_line(message), DIAGNOSTIC_WAIT);
}

/// Writes one bounded line that the host reads the console for.
pub fn announce(message: &str) {
    write(CONSOLE_PATH, &bounded_line(message), HOST_LINE_WAIT);
}

/// Writes one exact, newline-terminated line and waits until it has left the terminal's buffer.
///
/// It is for a line the host reads at the reset that follows: the reset discards what is still
/// buffered, and the host then takes the machine for lost.
pub fn last_line(text: &str) {
    let deadline = Instant::now() + HOST_LINE_WAIT;
    if let Ok(mut console) = open(CONSOLE_PATH) {
        send_through(&mut console, text, deadline);
    }
}

/// Writes what the terminal at `path` takes of `text` within `wait`, never blocking in a write.
fn write(path: &str, text: &str, wait: Duration) {
    let deadline = Instant::now() + wait;
    if let Ok(mut console) = open(path) {
        send(&mut console, text, deadline);
    }
}

fn open(path: &str) -> io::Result<File> {
    OpenOptions::new()
        .write(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY)
        .open(path)
}

/// A terminal that says how much of what it took has not reached the port.
trait Terminal: Write {
    fn unsent(&self) -> io::Result<usize>;
}

impl Terminal for File {
    fn unsent(&self) -> io::Result<usize> {
        let mut bytes: libc::c_int = 0;
        // SAFETY: the descriptor is open for as long as `self` is borrowed, and `TIOCOUTQ` writes
        // one `c_int` through a valid pointer to a local that outlives the call.
        if unsafe { libc::ioctl(self.as_raw_fd(), libc::TIOCOUTQ, &raw mut bytes) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(usize::try_from(bytes).unwrap_or(0))
    }
}

/// Offers `text` to the terminal until it has taken all of it, and says whether it did.
fn send(console: &mut impl Write, text: &str, deadline: Instant) -> bool {
    let mut rest = text.as_bytes();
    while !rest.is_empty() {
        match console.write(rest) {
            Ok(0) => return false,
            Ok(taken) => rest = &rest[taken..],
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(error) if error.kind() == ErrorKind::WouldBlock && Instant::now() < deadline => {
                std::thread::sleep(RETRY);
            }
            Err(_) => return false,
        }
    }
    true
}

/// Sends `text` and waits, until the same deadline, for the terminal's buffer to be empty.
///
/// `tcdrain` would do it without a bound, and a transmitter that has stopped never drains.
fn send_through(console: &mut impl Terminal, text: &str, deadline: Instant) {
    if !send(console, text, deadline) {
        return;
    }
    while console.unsent().is_ok_and(|bytes| bytes > 0) && Instant::now() < deadline {
        std::thread::sleep(RETRY);
    }
}

/// Renders one prefixed, newline-terminated line no longer than the fixed bound.
#[must_use]
pub fn bounded_line(message: &str) -> String {
    let mut line = String::with_capacity(MAX_LINE_BYTES + 1);
    line.push_str(PREFIX);
    for character in message.chars() {
        if line.len() + character.len_utf8() > MAX_LINE_BYTES {
            break;
        }
        line.push(if character.is_control() {
            ' '
        } else {
            character
        });
    }
    line.push('\n');
    line
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::io::Read as _;
    use std::os::fd::FromRawFd as _;
    use std::sync::mpsc;

    use super::*;

    /// A terminal nobody reads: what the guest's console is while a tenant floods it.
    fn terminal() -> (File, File) {
        let (mut master, mut slave) = (-1, -1);
        // SAFETY: both descriptors are written through valid pointers to locals that outlive the
        // call, and the three optional arguments may be null.
        let opened = unsafe {
            libc::openpty(
                &raw mut master,
                &raw mut slave,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        assert_eq!(opened, 0, "{}", std::io::Error::last_os_error());
        // SAFETY: `openpty` succeeded, so both are open descriptors that nothing else owns.
        unsafe { (File::from_raw_fd(master), File::from_raw_fd(slave)) }
    }

    /// A blocked writer holds the terminal's write lock, so a blocking write of the agent would
    /// wait behind it for as long as nobody drains the console.
    #[test]
    fn a_flooded_console_holds_the_agent_up_for_a_bounded_time_only() {
        let (mut master, mut slave) = terminal();
        let path = format!("/proc/self/fd/{}", slave.as_raw_fd());
        let reopened = path.clone();
        std::thread::spawn(move || while slave.write_all(&[b'x'; 4096]).is_ok() {});
        std::thread::sleep(Duration::from_millis(200));

        let (done, finished) = mpsc::channel();
        std::thread::spawn(move || {
            write(&reopened, "resident control session\n", DIAGNOSTIC_WAIT);
            let _ = done.send(());
        });
        finished
            .recv_timeout(Duration::from_secs(10))
            .expect("the write gave up");
        // The flood was still blocked the whole time: its bytes are what the console holds.
        assert_eq!(master.read(&mut [0; 1]).unwrap(), 1);
    }

    #[test]
    fn a_line_the_host_reads_waits_for_room_and_arrives_whole() {
        let (mut master, slave) = terminal();
        let path = format!("/proc/self/fd/{}", slave.as_raw_fd());
        write(&path, &"x".repeat(1 << 20), Duration::ZERO);

        let (seen, console) = mpsc::channel();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            let mut text = Vec::new();
            let mut chunk = [0; 4096];
            while !text.ends_with(b"power off\r\n") {
                let count = master.read(&mut chunk).unwrap();
                text.extend_from_slice(&chunk[..count]);
            }
            let _ = seen.send(());
        });
        write(&path, "soma-guest-agent: power off\n", HOST_LINE_WAIT);
        console
            .recv_timeout(Duration::from_secs(10))
            .expect("the whole line");
    }

    /// A serial terminal: a write fills the buffer, and only time moves the buffer to the port.
    struct Uart {
        buffer: RefCell<Vec<u8>>,
        port: RefCell<Vec<u8>>,
        /// Bytes that leave the buffer between two looks at it.
        rate: usize,
    }

    impl Uart {
        const ROOM: usize = 4096;

        fn flooded(rate: usize) -> Self {
            Self {
                buffer: RefCell::new(vec![b'x'; Self::ROOM]),
                port: RefCell::default(),
                rate,
            }
        }

        fn transmit(&self) {
            let mut buffer = self.buffer.borrow_mut();
            let count = self.rate.min(buffer.len());
            self.port.borrow_mut().extend(buffer.drain(..count));
        }
    }

    impl Write for Uart {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            let taken = bytes.len().min(Self::ROOM - self.buffer.borrow().len());
            self.buffer.borrow_mut().extend(&bytes[..taken]);
            self.transmit();
            if taken == 0 {
                return Err(ErrorKind::WouldBlock.into());
            }
            Ok(taken)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl Terminal for Uart {
        fn unsent(&self) -> io::Result<usize> {
            self.transmit();
            Ok(self.buffer.borrow().len())
        }
    }

    /// The host classes a reset by what reached the port, not by what the terminal accepted.
    #[test]
    fn a_line_before_a_reset_has_left_the_terminal_when_the_agent_goes_on() {
        let mut uart = Uart::flooded(64);
        let deadline = Instant::now() + HOST_LINE_WAIT;
        send_through(&mut uart, "soma-guest-agent: power off\n", deadline);
        assert!(uart.port.borrow().ends_with(b"power off\n"));
    }

    #[test]
    fn a_transmitter_that_has_stopped_delays_a_reset_until_the_deadline_only() {
        let mut uart = Uart::flooded(0);
        uart.buffer.borrow_mut().truncate(1);
        let started = Instant::now();
        send_through(&mut uart, "line\n", started + Duration::from_millis(50));
        assert!(started.elapsed() >= Duration::from_millis(50));
    }

    /// The question is one a terminal answers. A pseudo-terminal always answers zero, so that a
    /// serial port's answer counts its buffer is not shown here.
    #[test]
    fn a_terminal_answers_how_much_it_has_not_sent() {
        let (_master, slave) = terminal();
        assert_eq!(slave.unsent().unwrap(), 0);
    }

    #[test]
    fn lines_are_prefixed_terminated_and_bounded() {
        let line = bounded_line("boot ok");
        assert_eq!(line, "soma-guest-agent: boot ok\n");

        let long = bounded_line(&"x".repeat(1_000));
        assert_eq!(long.len(), MAX_LINE_BYTES + 1);
        assert!(long.ends_with('\n'));
    }

    #[test]
    fn control_characters_cannot_reach_the_console() {
        assert_eq!(bounded_line("a\x1b[2Jb\n"), "soma-guest-agent: a [2Jb \n");
    }
}
