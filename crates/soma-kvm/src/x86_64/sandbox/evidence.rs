//! Retained evidence of one sandbox run: milestones on one monotonic clock, the KVM phase
//! durations, the console capture, and every bounded counter.

use std::time::Instant;

use super::super::{
    event_loop::EventLoopReport, exits::ExitCounts, mmio::MmioCounters, ports::BusCounters,
    run::GuestExit, serial::SerialCounters, timing::PhaseTiming,
};

/// One named point on the sandbox timeline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Milestone {
    /// A restore validated the constant-size manifest identity and compatibility metadata.
    ValidateManifest,
    /// The KVM VM exists.
    CreateVm,
    /// Guest RAM is mapped and registered.
    MapRegister,
    /// A restore mapped the immutable memory object privately, without copying it.
    MapMemory,
    /// A restore walked the whole memory image, on an operator's diagnostic request.
    PrefaultMemory,
    /// A restore registered every certified memory slot.
    RegisterSlots,
    /// TSS window, in-kernel irqchip, and PIT exist.
    Platform,
    /// The device models are bound to the bus.
    Devices,
    /// The launch page slot is mapped and registered.
    LaunchPageMapped,
    /// Kernel, initramfs, and boot pages are in guest RAM.
    LoadGuest,
    /// vCPU 0 exists with its CPUID template and bootstrap registers.
    Vcpu,
    /// A restore installed every certified vCPU state group.
    VcpuRestored,
    /// Every irqfd and ioeventfd is registered.
    Events,
    /// The launch material is in the slot.
    LaunchPageWritten,
    /// The device thread is serving.
    EventLoop,
    /// vCPU 0 is armed: its worker thread exists and has installed its run mask.
    RunStart,
    /// The vCPU worker was about to make its first `KVM_RUN` call.
    FirstRunEntered,
    /// The first `KVM_RUN` call returned.
    FirstRunReturned,
    /// The kernel handed control to `/init` (from the console line's host timestamp).
    KernelInit,
    /// The guest overwrote the launch page domain (host-side poll).
    LaunchPageConsumed,
    /// The guest agent's connection on the control port is open.
    VsockConnected,
    /// The caller completed the authenticated handshake.
    Handshake,
    /// The caller received the authenticated `RepairComplete`, before the launch page slot is
    /// retired. From `Handshake` to here is the guest's remaining repair work plus the
    /// `Prepare` round trip.
    RepairReported,
    /// The caller observed the authenticated `RepairComplete` and the page was retired.
    LaunchPageRetired,
    /// The caller completed the fixed readiness probe.
    Ready,
    /// The guest agent reported `ready` on its console (host timestamp of that line).
    AgentReadyLine,
    /// One bounded command round-trip completed.
    Execute,
    /// The authenticated shutdown was acknowledged.
    Shutdown,
    /// vCPU 0 stopped.
    GuestExit,
    /// Every thread, descriptor, route, and mapping was released.
    Cleanup,
}

/// One milestone with its offset from the moment the sandbox started being created.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MilestoneMark {
    pub milestone: Milestone,
    pub elapsed_ns: u64,
}

/// The monotonic timeline of one sandbox.
pub(in crate::x86_64) struct Timeline {
    started: Instant,
    marks: Vec<MilestoneMark>,
}

impl Timeline {
    pub(in crate::x86_64) fn new() -> Self {
        Self {
            started: Instant::now(),
            marks: Vec::new(),
        }
    }

    pub(crate) fn mark(&mut self, milestone: Milestone) {
        self.mark_at(milestone, Instant::now());
    }

    pub(crate) fn mark_at(&mut self, milestone: Milestone, at: Instant) {
        self.marks.push(MilestoneMark {
            milestone,
            elapsed_ns: super::super::timing::saturating_ns(at.duration_since(self.started)),
        });
    }

    pub(crate) fn finish(mut self) -> Vec<MilestoneMark> {
        self.marks.sort_by_key(|mark| mark.elapsed_ns);
        self.marks
    }
}

/// Everything retained from one sandbox run.
#[derive(Clone, Debug)]
pub struct SandboxEvidence {
    /// The retained bytes of the diagnostic console, at most 256 KiB.
    ///
    /// A diagnostic boot's console is complete: every byte the guest wrote, and a guest that
    /// outgrows the bound fails the run instead. A serving machine's console is bounded and may
    /// be incomplete: it holds the first 128 KiB, then the most recent output, with one
    /// host-written line, `[soma: console output dropped here]`, where bytes were dropped
    /// between the two. That line is in-band and a guest can print the same bytes, so it is a
    /// hint for a reader and not proof that output was or was not dropped, and the absence of
    /// some bytes from a serving console does not show the guest never wrote them.
    pub serial: Vec<u8>,
    /// KVM creation phases as durations, in lifecycle order.
    pub phases: Vec<PhaseTiming>,
    /// Milestones in time order with offsets from creation start.
    pub timeline: Vec<MilestoneMark>,
    /// The exact command line written to the guest.
    pub cmdline: String,
    /// The validated PVH entry point.
    pub entry: u64,
    /// Guest-physical start and size of the initramfs.
    pub initramfs: Option<(u64, u64)>,
    /// How the guest stopped, or why the run failed.
    pub exit: Result<GuestExit, super::super::MachineError>,
    /// Every vCPU's own outcome, in index order.
    ///
    /// A machine with more than one processor can fail in a way the machine's own exit does not
    /// show: an application processor that stopped, faulted, or never started leaves the
    /// bootstrap processor waiting for it, and the report reads as a plain timeout unless each
    /// processor's result is kept.
    pub vcpus: Vec<Result<GuestExit, super::super::MachineError>>,
    /// Port-access counts by device.
    pub bus: BusCounters,
    /// Register-access counts inside the 16550 model.
    pub uart: SerialCounters,
    /// MMIO exits dispatched by the vCPU thread.
    pub mmio: MmioCounters,
    /// What the device thread did per slot.
    pub devices: EventLoopReport,
    /// Writes and flushes of the private head that the host's disk refused.
    pub lost_overlay_writes: u32,
    /// Writes and flushes of the durable volume that the host's disk refused.
    pub lost_volume_writes: u32,
    /// Whether the launch page was verified erased and its slot removed.
    pub launch_page_retired: bool,
    /// Both sides of every `KVM_RUN` vCPU 0 made.
    pub exits: ExitCounts,
}

impl SandboxEvidence {
    /// Whether the guest ended the machine itself and everything it wrote to its durable volume
    /// reached the disk.
    ///
    /// The guest cannot say the second: its kernel drops a page whose write failed, and the
    /// flush before a shutdown reports nothing. The private head ends with the machine, so what
    /// it lost is no part of this.
    #[must_use]
    pub fn stopped_cleanly(&self) -> bool {
        stopped_cleanly(&self.exit, self.lost_volume_writes)
    }

    /// Offset of the first mark for `milestone`, if it was recorded.
    #[must_use]
    pub fn at(&self, milestone: Milestone) -> Option<u64> {
        self.timeline
            .iter()
            .find(|mark| mark.milestone == milestone)
            .map(|mark| mark.elapsed_ns)
    }
}

fn stopped_cleanly<E>(exit: &Result<GuestExit, E>, lost_volume_writes: u32) -> bool {
    matches!(exit, Ok(exit) if exit.ended_by_the_guest()) && lost_volume_writes == 0
}

#[cfg(test)]
mod tests {
    use super::{GuestExit, stopped_cleanly};

    #[test]
    fn a_guest_that_left_in_order_did_not_stop_cleanly_if_its_volume_lost_writes() {
        assert!(stopped_cleanly::<()>(&Ok(GuestExit::Reset), 0));
        assert!(stopped_cleanly::<()>(&Ok(GuestExit::PowerOff), 0));
        assert!(!stopped_cleanly::<()>(&Ok(GuestExit::Reset), 1));
        assert!(!stopped_cleanly::<()>(&Ok(GuestExit::Paused), 0));
        assert!(!stopped_cleanly(&Err(()), 0));
    }
}
