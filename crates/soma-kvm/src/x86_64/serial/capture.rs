//! The bounded console capture behind the 16550 model, and what it does when it is full.
//!
//! A diagnostic boot runs under a deadline and proves something about its console, so a console
//! that outgrows the bound refuses the write and the proof fails closed. A serving machine has no
//! such end: its kernel log and anything a tenant writes to `/dev/console` accumulate for as long
//! as it lives, and none of that is a reason to stop the guest. It keeps the first half of the
//! bound, which holds the boot log the launch milestones are read from, and the most recent
//! output behind one marker line that says bytes were dropped between the two.

use std::time::Instant;

use crate::x86_64::error::{MachineError, Phase};

/// Upper bound on retained serial bytes.
pub(super) const SERIAL_CAPTURE_LIMIT: usize = 256 * 1024;
/// Upper bound on retained line marks; later lines are captured but not timestamped.
const LINE_MARK_LIMIT: usize = 4096;
/// The bytes of a serving console that are never dropped: its boot log.
const HEAD: usize = SERIAL_CAPTURE_LIMIT / 2;
/// How much of the oldest recent output is released at once, so a full console moves its tail
/// once per this many bytes rather than once per byte.
const DROP_CHUNK: usize = 32 * 1024;
/// The line left where a serving console dropped output.
pub(super) const GAP_MARKER: &[u8] = b"\n[soma: console output dropped here]\n";

/// What a full capture does with the next byte.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Overflow {
    /// Refuse it: the diagnostic boots, whose console is evidence.
    Refuse,
    /// Drop the oldest output after the boot log: a serving machine.
    DropOldest,
}

/// The host monotonic instant at which one captured console line was completed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LineMark {
    /// Byte offset one past the newline that completed the line.
    end_offset: usize,
    /// When the newline byte reached the model.
    at: Instant,
}

/// The retained console bytes and the instants their early lines completed.
pub(super) struct Capture {
    output: Vec<u8>,
    marks: Vec<LineMark>,
    overflow: Overflow,
    /// Whether output was dropped, after which offsets past the boot log no longer hold still.
    dropped: bool,
}

impl Capture {
    pub(super) const fn new(overflow: Overflow) -> Self {
        Self {
            output: Vec::new(),
            marks: Vec::new(),
            overflow,
            dropped: false,
        }
    }

    pub(super) fn output(&self) -> &[u8] {
        &self.output
    }

    pub(super) fn into_output(self) -> Vec<u8> {
        self.output
    }

    /// The instant the first line containing `needle` was completed, if it was captured.
    pub(super) fn line_instant(&self, needle: &[u8]) -> Option<Instant> {
        let mut start = 0;
        for mark in &self.marks {
            let line = self.output.get(start..mark.end_offset)?;
            if line.windows(needle.len()).any(|window| window == needle) {
                return Some(mark.at);
            }
            start = mark.end_offset;
        }
        None
    }

    /// Retains one byte, refusing it only where a full console is a failed proof.
    pub(super) fn push(&mut self, byte: u8) -> Result<(), MachineError> {
        if self.output.len() >= SERIAL_CAPTURE_LIMIT {
            match self.overflow {
                Overflow::Refuse => {
                    return Err(MachineError::invalid(
                        Phase::Run,
                        "serial capture exceeded 256 KiB before the guest stopped",
                    ));
                }
                Overflow::DropOldest => self.drop_oldest(),
            }
        }
        self.output.push(byte);
        if byte == b'\n' && !self.dropped && self.marks.len() < LINE_MARK_LIMIT {
            self.marks.push(LineMark {
                end_offset: self.output.len(),
                at: Instant::now(),
            });
        }
        Ok(())
    }

    /// Releases the oldest output behind the boot log, leaving the marker where it went.
    fn drop_oldest(&mut self) {
        if !self.dropped {
            self.dropped = true;
            self.output.splice(HEAD..HEAD, GAP_MARKER.iter().copied());
            // A mark past the boot log names an offset that is about to move.
            self.marks.retain(|mark| mark.end_offset <= HEAD);
        }
        let kept = HEAD + GAP_MARKER.len();
        self.output.drain(kept..kept + DROP_CHUNK);
    }
}
