//! Output another reader took out of a command's pipe is not waited for.

use std::io::{ErrorKind, PipeReader, Read as _, Write as _};
use std::os::fd::OwnedFd;
use std::process::ChildStdout;
use std::time::{Duration, Instant};

use crate::executor::pipes::stream;
use crate::executor::{OutputSink, RESIDENT_OUTPUT_BYTES, SinkFault};
use crate::output::OutputBudget;

/// A process group identifier above any the kernel assigns.
const NO_SUCH_GROUP: i32 = i32::MAX;

/// Takes whatever is left in the pipe while the loop delivers its first chunk.
struct Thief {
    pipe: PipeReader,
    delivered: usize,
    took: usize,
}

impl OutputSink for Thief {
    fn stdout(&mut self, bytes: &[u8]) -> Result<(), SinkFault> {
        self.delivered += bytes.len();
        let mut buffer = [0_u8; 1024];
        loop {
            // The loop made the pipe non-blocking, and that holds for every reader of it.
            match self.pipe.read(&mut buffer) {
                Ok(0) => break,
                Ok(count) => self.took += count,
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
        Ok(())
    }

    fn stderr(&mut self, _bytes: &[u8]) -> Result<(), SinkFault> {
        Ok(())
    }
}

#[test]
fn bytes_another_reader_took_are_not_polled_for_until_the_deadline() {
    // Two chunks are in the pipe when the child is seen to have exited, so both are owed. The
    // loop reads the first; a second reader of the pipe, which a guest process that opens the
    // agent's descriptor is, takes the other. The writing end stays open, as it does while any
    // process outside the group holds it, so the pipe never reads as closed.
    let (read_end, mut write_end) = std::io::pipe().expect("pipe");
    let thief = read_end.try_clone().expect("a second reader");
    write_end
        .write_all(&[b'x'; 2 * RESIDENT_OUTPUT_BYTES])
        .expect("two chunks");
    // The reading end of a pipe nobody writes to is readable, as the descriptor of a child
    // that has exited is.
    let (exit, exit_writer) = std::io::pipe().expect("pipe");
    drop(exit_writer);
    let exit = OwnedFd::from(exit);

    let mut sink = Thief {
        pipe: thief,
        delivered: 0,
        took: 0,
    };
    let mut budget = OutputBudget::new(1 << 20);
    let deadline = Instant::now() + Duration::from_secs(3);
    // No process is in this group: an identifier above the kernel's largest `pid_max`
    // (4194304) is never given out, so the holder scan finds no member whatever else runs on
    // the host or with what privilege, and signalling the group reaches nothing. Group 0 would
    // not do, because a process whose group leader is outside the pid namespace reads as
    // group 0.
    let observed = stream(
        (Some(ChildStdout::from(OwnedFd::from(read_end))), None),
        &mut budget,
        &mut sink,
        deadline,
        NO_SUCH_GROUP,
        Some(&exit),
    );

    assert_eq!(sink.delivered, RESIDENT_OUTPUT_BYTES);
    assert_eq!(sink.took, RESIDENT_OUTPUT_BYTES);
    // Owing the taken chunk on made every wait a poll without a timeout, to the deadline, and
    // then ended the command as a timeout.
    assert!(!observed.timed_out);
    assert!(Instant::now() < deadline);
    drop(write_end);
}
