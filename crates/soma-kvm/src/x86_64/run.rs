//! The bounded `KVM_RUN` loop shared by the halt guest and the kernel boot.
//!
//! How long a vCPU KVM reports as not runnable waits before calling `KVM_RUN` again.
const PARK_RETRY: Duration = Duration::from_millis(1);

use std::{thread, time::Duration};

use kvm_ioctls::{VcpuExit, VcpuFd};

use super::{
    error::{MachineError, MachineErrorKind, Phase},
    exits::ExitLedger,
    kick,
    mmio::MmioDispatch,
    ports::{PortBusHandle, PortEvent},
    watchdog::PauseSignal,
};

/// How the guest stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GuestExit {
    /// The guest executed `hlt` and KVM returned `KVM_EXIT_HLT`.
    Halt,
    /// The guest triple-faulted or otherwise reached `KVM_EXIT_SHUTDOWN`.
    Shutdown,
    /// The guest pulsed the keyboard-controller CPU-reset line, as `reboot=k` does.
    Reset,
    /// The guest reset its machine just after its agent printed the power-off line: a shutdown.
    PowerOff,
    /// SOMA stopped the vCPU because the expected serial sentinel arrived.
    Sentinel,
    /// SOMA kicked the vCPU out of `KVM_RUN` so its state could be captured.
    ///
    /// The guest is still live and the vCPU descriptor is handed back to the caller instead
    /// of being dropped, because a paused machine is about to be read, not released.
    Paused,
}

/// How a guest ended its own machine, when it did.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GuestEnd {
    /// The guest pulsed the reset line: a restart from inside.
    Reboot,
    /// The guest wrote the power-off byte: a shutdown from inside.
    PowerOff,
}

impl GuestExit {
    /// The end this exit is, when the guest asked for it from inside.
    #[must_use]
    pub const fn guest_end(self) -> Option<GuestEnd> {
        match self {
            Self::Reset => Some(GuestEnd::Reboot),
            Self::PowerOff => Some(GuestEnd::PowerOff),
            Self::Halt | Self::Shutdown | Self::Sentinel | Self::Paused => None,
        }
    }

    /// Whether the guest ended the machine itself rather than being stopped inside it.
    #[must_use]
    pub const fn ended_by_the_guest(self) -> bool {
        matches!(
            self,
            Self::Halt | Self::Shutdown | Self::Reset | Self::PowerOff | Self::Sentinel
        )
    }
}

/// Runs the vCPU until it stops, an unexpected exit occurs, or the watchdog interrupts it.
///
/// Port I/O is dispatched through the shared `bus`, MMIO through `mmio` when the machine has a
/// device bus; when `sentinel` is given the loop stops as soon as the captured serial output
/// ends with it. An interruption is a pause when `pause` was requested, a deadline failure when
/// it was cancelled, and otherwise nothing: an aborted pause's kick or a signal the embedding
/// process sent this thread is absorbed and the guest runs on.
///
/// `ledger` records each side of `KVM_RUN`. It is the only account of where a resume spends
/// its time between the vCPU being armed and the guest doing anything the host can observe.
pub(crate) fn run(
    vcpu: &mut VcpuFd,
    bus: &PortBusHandle,
    mut mmio: Option<&mut MmioDispatch>,
    sentinel: Option<&[u8]>,
    pause: &PauseSignal,
    ledger: &ExitLedger,
) -> Result<GuestExit, MachineError> {
    let mut sampler = ledger.sampler();
    loop {
        // Both are read here, after any kick was consumed below, so a request stored before the
        // kick that announced it is always seen.
        //
        // Known limit, from reading KVM's contract and not seen on a host: KVM finishes a port or
        // MMIO instruction only on the next entry, so a pause claimed right after such an exit
        // leaves it unfinished. A pause in place loses nothing, because the same vCPU enters
        // again. A machine restored from state captured here can run the instruction a second
        // time, one console byte twice for example. Closing it takes one entry with
        // `immediate_exit` set before the claim, and a test of that takes KVM (ADR 0058).
        if pause.try_claim() {
            return Ok(GuestExit::Paused);
        }
        if pause.is_cancelled() {
            return Err(MachineError::new(Phase::Run, MachineErrorKind::Timeout));
        }
        sampler.entering();
        let exit = vcpu.run();
        sampler.returned(&exit);
        match exit {
            Ok(VcpuExit::MmioRead(address, data)) => match mmio.as_deref_mut() {
                Some(dispatch) => dispatch.read(address, data)?,
                None => return Err(unexpected(&VcpuExit::MmioRead(address, data))),
            },
            Ok(VcpuExit::MmioWrite(address, data)) => match mmio.as_deref_mut() {
                Some(dispatch) => dispatch.write(address, data)?,
                None => return Err(unexpected(&VcpuExit::MmioWrite(address, data))),
            },
            Ok(VcpuExit::IoIn(port, data)) => bus.io_in(port, data),
            Ok(VcpuExit::IoOut(port, data)) => match bus.io_out(port, data)? {
                // A shutdown from inside ends the machine through the same reset; the agent's
                // console line just before it is what says it was a shutdown (SOMA#258).
                PortEvent::Reset => {
                    let powered_off = bus.with_serial(|serial| shut_down(serial.output()));
                    return Ok(if powered_off {
                        GuestExit::PowerOff
                    } else {
                        GuestExit::Reset
                    });
                }
                PortEvent::Continue => {
                    // The console is the only device on the port bus, so the sentinel is checked
                    // through the shared bus rather than a thread-local copy of it.
                    let reached = sentinel.is_some_and(|expected| {
                        bus.with_serial(|serial| ends_with(serial.output(), expected))
                    });
                    if reached {
                        return Ok(GuestExit::Sentinel);
                    }
                }
            },
            Ok(VcpuExit::Hlt) => return Ok(GuestExit::Halt),
            Ok(VcpuExit::Shutdown) => return Ok(GuestExit::Shutdown),
            Ok(VcpuExit::Intr) => kick::consume_pending()?,
            Ok(exit) => return Err(unexpected(&exit)),
            // KVM returns without delivering the kick, so it is still pending and would
            // interrupt every later entry. It is taken here and the top of the loop decides what
            // it meant; an interruption that meant nothing is not a deadline.
            Err(error) if error.errno() == libc::EINTR => kick::consume_pending()?,
            // KVM reports `EAGAIN` for a vCPU that is not runnable yet and cannot be blocked,
            // which is an application processor whose start-up signal has not arrived. It is not
            // a failure and must not end the thread: the guest's own SMP bringup sends the
            // INIT/SIPI a moment later, and a thread that has already left would never run it.
            // Sleep rather than spin, and let the machine's own deadline end the run if the
            // signal never arrives.
            Err(error) if error.errno() == libc::EAGAIN => {
                if pause.try_claim() {
                    return Ok(GuestExit::Paused);
                }
                thread::sleep(PARK_RETRY);
            }
            Err(error) => return Err(MachineError::os(Phase::Run, error)),
        }
    }
}

fn unexpected(exit: &VcpuExit<'_>) -> MachineError {
    MachineError::new(Phase::Run, MachineErrorKind::UnexpectedExit(classify(exit)))
}

/// True when `output` ends with `expected` followed by at most one line terminator.
/// The console line the guest agent prints just before a shutdown's reset; the same text as
/// `soma_guest::POWER_OFF_LINE`, which the agent prints.
pub const POWER_OFF_LINE: &str = "soma-guest-agent: power off";

/// Whether the agent's power-off line is among the console's last lines.
///
/// The kernel prints its own lines between the agent's and the reset, so the line is looked for
/// in the tail rather than only at the end.
fn shut_down(output: &[u8]) -> bool {
    const TAIL: usize = 4096;
    let tail = &output[output.len().saturating_sub(TAIL)..];
    tail.split(|byte| *byte == b'\n')
        .any(|line| line.strip_suffix(b"\r").unwrap_or(line) == POWER_OFF_LINE.as_bytes())
}

fn ends_with(output: &[u8], expected: &[u8]) -> bool {
    let trimmed = output
        .strip_suffix(b"\r\n")
        .or_else(|| output.strip_suffix(b"\n"))
        .unwrap_or(output);
    !expected.is_empty() && trimmed.ends_with(expected)
}

/// Names an exit without copying guest data into error text.
fn classify(exit: &VcpuExit<'_>) -> String {
    match exit {
        VcpuExit::IoIn(port, _) => format!("io in port {port:#x}"),
        VcpuExit::IoOut(port, _) => format!("io out port {port:#x}"),
        VcpuExit::MmioRead(address, _) => format!("mmio read {address:#x}"),
        VcpuExit::MmioWrite(address, _) => format!("mmio write {address:#x}"),
        VcpuExit::Shutdown => "shutdown".to_owned(),
        VcpuExit::FailEntry(reason, cpu) => format!("fail entry reason {reason:#x} cpu {cpu}"),
        VcpuExit::InternalError => "internal error".to_owned(),
        other => format!("{other:?}")
            .split('(')
            .next()
            .unwrap_or("unknown")
            .to_owned(),
    }
}

#[cfg(test)]
mod tests {

    /// A reset after the agent's power-off line is a shutdown, even with kernel lines after it;
    /// a reset without it is a restart (SOMA#258).
    #[test]
    fn only_a_reset_after_the_power_off_line_is_a_shutdown() {
        let shutdown = b"soma-guest-agent: ready\r\nsoma-guest-agent: power off\r\n[ 9.1] reboot: Restarting system\r\n";
        assert!(super::shut_down(shutdown));
        let restart = b"soma-guest-agent: ready\r\n[ 9.1] reboot: Restarting system\r\n";
        assert!(!super::shut_down(restart));
        assert!(!super::shut_down(b"echo soma-guest-agent: power off now\n"));
    }

    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    #[test]
    fn the_power_off_line_is_the_one_the_guest_agent_prints() {
        assert_eq!(super::POWER_OFF_LINE, soma_guest::POWER_OFF_LINE);
    }
    use super::*;

    #[test]
    fn sentinel_match_tolerates_one_trailing_newline() {
        assert!(ends_with(b"boot log\nSOMA-BOOT-ab\n", b"SOMA-BOOT-ab"));
        assert!(ends_with(b"SOMA-BOOT-ab\r\n", b"SOMA-BOOT-ab"));
        assert!(ends_with(b"SOMA-BOOT-ab", b"SOMA-BOOT-ab"));
        assert!(!ends_with(b"SOMA-BOOT-ab\n\n", b"SOMA-BOOT-ab"));
        assert!(!ends_with(b"SOMA-BOOT-a", b"SOMA-BOOT-ab"));
        assert!(!ends_with(b"anything", b""));
    }

    #[test]
    fn classification_omits_guest_bytes() {
        let mut data = [0xde_u8, 0xad];
        assert_eq!(classify(&VcpuExit::IoOut(0x80, &data)), "io out port 0x80");
        assert_eq!(
            classify(&VcpuExit::IoIn(0x60, &mut data)),
            "io in port 0x60"
        );
        assert_eq!(classify(&VcpuExit::Shutdown), "shutdown");
        assert_eq!(classify(&VcpuExit::Hlt), "Hlt");
    }
}
