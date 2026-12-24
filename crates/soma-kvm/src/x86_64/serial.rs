//! A bounded output-only 16550 model on the diagnostic port `0x3f8`.
//!
//! The model exists so the Linux 8250 driver detects `ttyS0`, treats the transmitter as always
//! empty, and never blocks on a receive path that does not exist. Guest writes to the transmit
//! holding register append to a bounded capture buffer. A diagnostic boot's overflow is a typed
//! failure; a serving machine's drops its oldest output instead, because a long-lived guest
//! filling its console is not a fault. When a transmit-interrupt line is attached, enabling
//! `THRI` raises it so tty writes do not stall. No register is part of a snapshot: a restored
//! machine starts from [`Serial::rearm_transmitter`] instead (ADR 0081).

mod capture;
#[cfg(test)]
mod tests;

use std::{sync::Arc, time::Instant};

use vmm_sys_util::eventfd::EventFd;

use self::capture::{Capture, Overflow};
use super::{console_tap::ConsoleTap, error::MachineError};

/// The first of the eight `x86` I/O ports owned by the model.
pub(crate) const SERIAL_BASE: u16 = 0x3f8;
/// Number of consecutive ports the model claims.
pub(crate) const SERIAL_PORTS: u16 = 8;
/// The legacy GSI for `COM1`.
pub(crate) const SERIAL_GSI: u32 = 4;

const IER_THRI: u8 = 0x02;
const IER_MASK: u8 = 0x0f;
const IIR_NO_INTERRUPT: u8 = 0x01;
const IIR_THRI: u8 = 0x02;
const IIR_FIFO_ENABLED: u8 = 0xc0;
const FCR_ENABLE_FIFO: u8 = 0x01;
const LCR_DLAB: u8 = 0x80;
const MCR_MASK: u8 = 0x1f;
const MCR_LOOP: u8 = 0x10;
/// Transmitter holding register empty and transmitter empty.
const LSR_THRE_TEMT: u8 = 0x60;
/// Clear to send, data set ready, and carrier detect asserted.
const MSR_IDLE: u8 = 0xb0;

/// Bounded counts of every port-access class the model saw.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SerialCounters {
    pub thr_writes: u64,
    pub ier_writes: u64,
    pub lsr_reads: u64,
    pub iir_reads: u64,
    pub other_reads: u64,
    pub other_writes: u64,
    pub interrupts_raised: u64,
}

impl SerialCounters {
    fn bump(counter: &mut u64) {
        *counter = counter.saturating_add(1);
    }
}

/// The 16550 register file and capture buffer.
pub(crate) struct Serial {
    ier: u8,
    lcr: u8,
    mcr: u8,
    scratch: u8,
    divisor: [u8; 2],
    fifo_enabled: bool,
    thri_pending: bool,
    capture: Capture,
    counters: SerialCounters,
    interrupt: Option<EventFd>,
    tap: Option<Arc<ConsoleTap>>,
    /// The last bytes written, bounded by the tap's needle length.
    tap_tail: Vec<u8>,
}

impl Serial {
    /// Creates a diagnostic boot's model, which raises `interrupt` when the guest enables
    /// transmit interrupts and fails the run when the console outgrows its bound.
    pub(crate) fn new(interrupt: Option<EventFd>) -> Self {
        Self::build(interrupt, None, Overflow::Refuse)
    }

    /// Creates a serving machine's model, which also offers every byte to a live console tap
    /// and never fails a write: a full console drops its oldest output after the boot log.
    pub(crate) fn serving(interrupt: Option<EventFd>, tap: Option<Arc<ConsoleTap>>) -> Self {
        Self::build(interrupt, tap, Overflow::DropOldest)
    }

    fn build(interrupt: Option<EventFd>, tap: Option<Arc<ConsoleTap>>, overflow: Overflow) -> Self {
        Self {
            ier: 0,
            lcr: 0,
            mcr: 0,
            scratch: 0,
            divisor: [0; 2],
            fifo_enabled: false,
            thri_pending: false,
            capture: Capture::new(overflow),
            counters: SerialCounters::default(),
            tap_tail: Vec::with_capacity(tap.as_ref().map_or(0, |tap| tap.needle().len())),
            interrupt,
            tap,
        }
    }

    /// Puts the transmitter where a restored guest needs it, whatever the guest was doing.
    ///
    /// A snapshot carries none of these registers. Linux caches the interrupt-enable register and
    /// writes it only on a change, so a guest captured while it transmitted believes `THRI` is on,
    /// never writes it again, and waits for ever for an interrupt a fresh model does not raise.
    /// `THRI` is therefore on and one interrupt is raised. A guest that was not transmitting finds
    /// nothing to send, and its next change of the register states its own value.
    ///
    /// The line must already be routed, after the captured interrupt controller is installed.
    pub(crate) fn rearm_transmitter(&mut self) {
        self.ier = IER_THRI;
        self.raise();
    }

    pub(crate) fn output(&self) -> &[u8] {
        self.capture.output()
    }

    /// The instant the first line containing `needle` was completed, if it was captured.
    pub(crate) fn line_instant(&self, needle: &[u8]) -> Option<Instant> {
        self.capture.line_instant(needle)
    }

    pub(crate) fn into_output(self) -> Vec<u8> {
        self.capture.into_output()
    }

    pub(crate) const fn counters(&self) -> SerialCounters {
        self.counters
    }

    /// Handles a one-byte guest write to `SERIAL_BASE + offset`.
    pub(crate) fn write(&mut self, offset: u16, value: u8) -> Result<(), MachineError> {
        match (offset, self.dlab()) {
            (0, true) => self.divisor[0] = value,
            (1, true) => self.divisor[1] = value,
            (0, false) => {
                SerialCounters::bump(&mut self.counters.thr_writes);
                self.capture(value)?;
                if self.ier & IER_THRI != 0 {
                    self.raise();
                }
            }
            (1, false) => {
                SerialCounters::bump(&mut self.counters.ier_writes);
                self.ier = value & IER_MASK;
                if self.ier & IER_THRI != 0 {
                    self.raise();
                } else {
                    self.thri_pending = false;
                }
            }
            (2, _) => self.fifo_enabled = value & FCR_ENABLE_FIFO != 0,
            (3, _) => self.lcr = value,
            (4, _) => self.mcr = value & MCR_MASK,
            (7, _) => self.scratch = value,
            _ => SerialCounters::bump(&mut self.counters.other_writes),
        }
        Ok(())
    }

    /// Handles a one-byte guest read from `SERIAL_BASE + offset`.
    pub(crate) fn read(&mut self, offset: u16) -> u8 {
        match (offset, self.dlab()) {
            (0, true) => self.divisor[0],
            (1, true) => self.divisor[1],
            (0, false) => {
                SerialCounters::bump(&mut self.counters.other_reads);
                0
            }
            (1, false) => self.ier,
            (2, _) => {
                SerialCounters::bump(&mut self.counters.iir_reads);
                self.interrupt_identification()
            }
            (3, _) => self.lcr,
            (4, _) => self.mcr,
            (5, _) => {
                SerialCounters::bump(&mut self.counters.lsr_reads);
                LSR_THRE_TEMT
            }
            (6, _) => self.modem_status(),
            (7, _) => self.scratch,
            _ => {
                SerialCounters::bump(&mut self.counters.other_reads);
                0xff
            }
        }
    }

    const fn dlab(&self) -> bool {
        self.lcr & LCR_DLAB != 0
    }

    /// Reading IIR acknowledges a pending transmit interrupt, as on real hardware.
    fn interrupt_identification(&mut self) -> u8 {
        let fifo = if self.fifo_enabled {
            IIR_FIFO_ENABLED
        } else {
            0
        };
        if self.thri_pending {
            self.thri_pending = false;
            fifo | IIR_THRI
        } else {
            fifo | IIR_NO_INTERRUPT
        }
    }

    /// In loopback the modem inputs mirror the modem-control outputs; otherwise the line is idle.
    const fn modem_status(&self) -> u8 {
        if self.mcr & MCR_LOOP == 0 {
            return MSR_IDLE;
        }
        let mut status = 0;
        if self.mcr & 0x02 != 0 {
            status |= 0x10;
        }
        if self.mcr & 0x01 != 0 {
            status |= 0x20;
        }
        if self.mcr & 0x04 != 0 {
            status |= 0x40;
        }
        if self.mcr & 0x08 != 0 {
            status |= 0x80;
        }
        status
    }

    fn capture(&mut self, byte: u8) -> Result<(), MachineError> {
        self.capture.push(byte)?;
        self.offer_to_tap(byte);
        Ok(())
    }

    /// Feeds one byte to the live console tap, keeping only a needle-sized window.
    fn offer_to_tap(&mut self, byte: u8) {
        let Some(tap) = &self.tap else {
            return;
        };
        let needle = tap.needle();
        if needle.is_empty() {
            return;
        }
        if self.tap_tail.len() == needle.len() {
            self.tap_tail.remove(0);
        }
        self.tap_tail.push(byte);
        if self.tap_tail == needle {
            tap.record(Instant::now());
        }
    }

    fn raise(&mut self) {
        self.thri_pending = true;
        if let Some(line) = &self.interrupt {
            // A failed eventfd write only delays the guest's tty flush; it never corrupts state.
            if line.write(1).is_ok() {
                SerialCounters::bump(&mut self.counters.interrupts_raised);
            }
        }
    }
}
