//! Ordered teardown: reclaim every vCPU, stop the device thread, deregister every route, retire
//! a still-mapped launch page, release the VM and mappings, and assemble the evidence.

use std::{sync::PoisonError, time::Duration};

use super::{Milestone, Paused, Running, SandboxEvidence, SandboxMachine, Stage};
use crate::virtio::{BlockDevice, MmioBus, MmioTransport};
use crate::x86_64::{
    error::{MachineError, Phase},
    event_loop::EventLoopReport,
    mmio::MmioCounters,
    ports::{BusCounters, PortBusHandle},
    run::GuestExit,
    serial::{SERIAL_GSI, SerialCounters},
    watchdog::{CANCELLATION_GRACE, RunReport, total_mmio},
};

const KERNEL_INIT_LINE: &[u8] = b"Run /init as init process";
const AGENT_READY_LINE: &[u8] = b"soma-guest-agent: ready";

impl SandboxMachine {
    /// Stops the guest for good while it still owns everything.
    ///
    /// The device thread is joined and every vCPU is kicked out of `KVM_RUN` and never
    /// re-entered,
    /// so once this returns the guest cannot execute another instruction, whatever stage the
    /// machine was in. The VM, its memory, and its descriptors are still held and are released by
    /// [`SandboxMachine::finish`], which is the expensive half: closing the VM waits on KVM tearing
    /// down every guest mapping. A caller that must answer promptly halts, answers, and finishes
    /// afterwards.
    ///
    /// A vCPU that does not leave `KVM_RUN` within the cancellation grace aborts the process
    /// rather than leaving a live vCPU behind, exactly as a cancelled run does.
    pub fn halt(&mut self) {
        // A machine that is not running has no vCPU in `KVM_RUN`, which is the whole guarantee,
        // so the refusal that stage produces says nothing a caller needs.
        let _ignored = self.pause(CANCELLATION_GRACE);
    }

    /// Reclaims every vCPU within `exit_deadline`, stops the device thread, deregisters every
    /// route, releases every mapping and descriptor, and returns the evidence.
    pub fn finish(mut self, exit_deadline: Duration) -> SandboxEvidence {
        let (reports, devices, retired) = self.stop(exit_deadline);
        let ports = self.ports.take();
        let (serial, bus, uart, marks) = ports.and_then(PortBusHandle::into_inner).map_or_else(
            || {
                (
                    Vec::new(),
                    BusCounters::default(),
                    SerialCounters::default(),
                    Vec::new(),
                )
            },
            |bus| {
                let serial = bus.serial();
                let marks = vec![
                    (Milestone::KernelInit, serial.line_instant(KERNEL_INIT_LINE)),
                    (
                        Milestone::AgentReadyLine,
                        serial.line_instant(AGENT_READY_LINE),
                    ),
                ];
                (
                    serial.output().to_vec(),
                    bus.counters(),
                    bus.serial_counters(),
                    marks,
                )
            },
        );
        // Every dispatcher's counters are summed, so the evidence counts what the whole machine
        // did rather than what the bootstrap processor happened to do.
        let mmio: MmioCounters = total_mmio(&reports);
        let exit = machine_exit(&reports);
        let vcpus: Vec<Result<GuestExit, MachineError>> =
            reports.iter().map(|report| report.result.clone()).collect();
        // A pause returns live vCPU descriptors. Close them before their VM and RAM.
        drop(reports);
        let Self {
            machine,
            shared,
            clock,
            timeline,
            cmdline,
            entry,
            initramfs,
            exits,
            ..
        } = self;
        let (lost_overlay_writes, lost_volume_writes) = lost_writes(&shared.lock());
        drop(shared);
        drop(machine);
        let mut timeline = timeline
            .into_inner()
            .unwrap_or_else(PoisonError::into_inner);
        for (milestone, at) in marks {
            if let Some(at) = at {
                timeline.mark_at(milestone, at);
            }
        }
        // The vCPU threads cannot mark the shared timeline while they run, so the two sides of
        // the machine's first `KVM_RUN` are transcribed here from the offsets it recorded.
        for (milestone, at) in [
            (Milestone::FirstRunEntered, exits.first_entry()),
            (Milestone::FirstRunReturned, exits.first_return()),
        ] {
            if let Some(at) = at {
                timeline.mark_at(milestone, at);
            }
        }
        timeline.mark(Milestone::Cleanup);
        let mut clock = clock;
        clock.lap(Phase::Cleanup);
        let (_, phases) = clock.finish();
        SandboxEvidence {
            serial,
            phases,
            timeline: timeline.finish(),
            cmdline,
            entry,
            initramfs,
            exit,
            vcpus,
            bus,
            uart,
            mmio,
            devices,
            lost_overlay_writes,
            lost_volume_writes,
            launch_page_retired: retired,
            exits: exits.counts(),
        }
    }

    fn stop(&mut self, exit_deadline: Duration) -> (Vec<RunReport>, EventLoopReport, bool) {
        let stage = std::mem::replace(self.stage.get_mut(), Stage::Stopped);
        let (reports, devices) = match stage {
            Stage::Running(running) => {
                let Running {
                    context,
                    vcpus,
                    event_loop,
                } = running;
                let mut reports = Vec::with_capacity(vcpus.len());
                let mut remaining = vcpus.into_iter();
                // The bootstrap processor decides when the machine has stopped. Every other
                // processor is interrupted the moment it does, because a guest that is already
                // going down leaves them idle inside KVM_RUN with nothing left to run.
                if let Some(bootstrap) = remaining.next() {
                    reports.push(bootstrap.wait(exit_deadline));
                }
                for run in remaining {
                    reports.push(run.pause(CANCELLATION_GRACE));
                }
                drop(context);
                self.mark(Milestone::GuestExit);
                self.clock.lap(Phase::Run);
                let devices = match event_loop.stop() {
                    Some((devices, mut notify, mut irq)) => {
                        notify.unregister(&self.machine.vm);
                        irq.unregister(&self.machine.vm);
                        devices
                    }
                    None => EventLoopReport::default(),
                };
                (reports, devices)
            }
            Stage::Prepared(prepared) => {
                let super::Prepared {
                    vcpus,
                    serial_line,
                    mut irq,
                    mut notify,
                    restored: _,
                } = prepared;
                drop(vcpus);
                notify.unregister(&self.machine.vm);
                irq.unregister(&self.machine.vm);
                // A machine that ran moved this line into its console model, which closes it;
                // one that never ran still holds it registered here.
                let _ignored = (self.machine.vm).unregister_irqfd(&serial_line, SERIAL_GSI);
                drop(serial_line);
                (
                    never_ran("sandbox never started"),
                    EventLoopReport::default(),
                )
            }
            Stage::Paused(paused) => {
                let Paused {
                    reports, devices, ..
                } = *paused;
                let report = devices.map_or_else(EventLoopReport::default, |devices| {
                    let (report, mut notify, mut irq) = devices.release();
                    notify.unregister(&self.machine.vm);
                    irq.unregister(&self.machine.vm);
                    report
                });
                (reports, report)
            }
            Stage::Stopped => (
                never_ran("sandbox already stopped"),
                EventLoopReport::default(),
            ),
        };
        let retired = if self.launch_page_retired() {
            true
        } else {
            self.retire_launch_page().is_ok()
        };
        (reports, devices, retired)
    }
}

/// What the host's disk refused to take from the guest, for the private head and the volumes.
pub(in crate::x86_64) fn lost_writes(bus: &MmioBus) -> (u32, u32) {
    let lost = |disk: Option<&MmioTransport<BlockDevice>>| {
        disk.map_or(0, |disk| disk.device().counters().lost_writes)
    };
    let mut volume_lost = lost(bus.volume());
    for index in 0..u8::try_from(crate::virtio::EXTRA_VOLUME_SLOT_COUNT).unwrap_or(0) {
        volume_lost = volume_lost.saturating_add(lost(bus.extra_volume(index)));
    }
    (lost(bus.overlay()), volume_lost)
}

/// The machine's outcome: the first failure any vCPU reported, or the first exit.
fn machine_exit(reports: &[RunReport]) -> Result<GuestExit, MachineError> {
    let mut first = None;
    for report in reports {
        match &report.result {
            Err(error) => return Err(error.clone()),
            Ok(exit) if first.is_none() => first = Some(*exit),
            Ok(_) => {}
        }
    }
    first.ok_or_else(|| MachineError::invalid(Phase::Run, "no vCPU reported an exit"))
}

fn never_ran(reason: &'static str) -> Vec<RunReport> {
    vec![RunReport {
        mmio: None,
        result: Err(MachineError::invalid(Phase::Run, reason)),
        vcpu: None,
    }]
}
