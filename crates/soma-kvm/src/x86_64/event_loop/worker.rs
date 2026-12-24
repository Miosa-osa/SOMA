//! The device worker thread: drain host work, network frames and queue notifications in bounded passes.

use super::{
    ControlOperation, Epoll, EpollEvent, EventFd, EventLoopReport, EventSet,
    INTERRUPT_CONFIG_CHANGE, IrqLines, NET_RX_QUEUE, NotifyFds, PASS_LIMIT, RawFd, ServiceError,
    ServiceReport, SharedBus, SharedRam, Slot, TOKEN_HOST_WORK, TOKEN_NET_RX, TOKEN_STOP,
    WORK_BUDGET, bump,
};
use crate::virtio::GuestAddress;
use std::{io, sync::Arc};

pub(super) struct Worker {
    pub(super) shared: Arc<SharedBus>,
    pub(super) memory: SharedRam,
    pub(super) notify: NotifyFds,
    pub(super) irq: IrqLines,
    pub(super) host_work: EventFd,
    pub(super) stop: Arc<EventFd>,
    pub(super) epoll: Epoll,
    pub(super) net_rx: Option<RawFd>,
    pub(super) net_rx_armed: bool,
    pub(super) report: EventLoopReport,
    pub(super) block_scratch: Vec<u8>,
    pub(super) block_ranges: Vec<(GuestAddress, usize)>,
}

impl Worker {
    pub(super) fn run(mut self) -> Self {
        self.reassert_interrupts();
        let mut events = vec![EpollEvent::default(); self.notify.entries().len() + 3];
        'serve: loop {
            let ready = match self.epoll.wait(-1, &mut events) {
                Ok(ready) => ready,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => break 'serve,
            };
            // Taking the request is what stops the thread: one that was taken back is gone.
            if events[..ready]
                .iter()
                .any(|event| event.data() == TOKEN_STOP)
                && self.stop.read().is_ok()
            {
                break 'serve;
            }
            for event in &events[..ready] {
                match event.data() {
                    TOKEN_STOP => {}
                    TOKEN_HOST_WORK => self.host_work(),
                    TOKEN_NET_RX => {
                        bump(&mut self.report.host_wakeups);
                        self.net_frames();
                    }
                    token => self.queue_work(token),
                }
            }
        }
        self
    }

    /// Raises every line whose transport still shows an interrupt the guest has not acknowledged.
    ///
    /// A capture's final drain completes chains with no worker to signal them, and a restore
    /// carries that status with no edge behind it, so a starting or resumed thread repeats the
    /// edge. A repeated virtio-mmio interrupt only makes the guest re-read `InterruptStatus`.
    fn reassert_interrupts(&mut self) {
        let bus = self.shared.lock();
        for slot in bus.device_set().present() {
            if bus.interrupt_status(slot) != 0 && self.irq.signal_slot(slot) {
                bump(&mut self.report.slots[usize::from(slot.index())].interrupts);
            }
        }
    }

    /// Delivers whatever the host side already holds for the guest.
    ///
    /// Both host-fed slots are served, because the eventfd says only that the host produced
    /// work, not which device it belongs to: a caller that raises the network link has host
    /// frames to place exactly as a control-channel writer has vsock packets to place.
    pub(super) fn host_work(&mut self) {
        let _ignored = self.host_work.read();
        bump(&mut self.report.host_wakeups);
        let mut hit_pass_limit = true;
        for _ in 0..PASS_LIMIT {
            let exhausted = {
                let mut bus = self.shared.lock();
                let outcome = bus.deliver_inbound(Slot::Vsock, &self.memory, WORK_BUDGET);
                finish_pass_locked(&self.irq, &mut self.report, Slot::Vsock, 0, outcome)
            };
            self.shared.notify_all();
            if !exhausted {
                hit_pass_limit = false;
                break;
            }
        }
        if hit_pass_limit {
            let _ignored = self.host_work.write(1);
        }
        self.arm_net_rx();
        self.net_frames();
        self.memory_config_change();
    }

    fn arm_net_rx(&mut self) {
        if let Some(fd) = self.net_rx
            && !self.net_rx_armed
            && self
                .epoll
                .ctl(
                    ControlOperation::Add,
                    fd,
                    EpollEvent::new(EventSet::IN, TOKEN_NET_RX),
                )
                .is_ok()
        {
            self.net_rx_armed = true;
        }
    }

    fn disarm_net_rx(&mut self) {
        if let Some(fd) = self.net_rx
            && self.net_rx_armed
        {
            let _ignored = self
                .epoll
                .ctl(ControlOperation::Delete, fd, EpollEvent::default());
            self.net_rx_armed = false;
        }
    }

    /// Raises the memory device's interrupt when the host has changed its requested size and the
    /// guest has not yet acknowledged it.
    ///
    /// The interrupt line belongs to this thread, so a host that flags a configuration change
    /// wakes it rather than signalling the line itself.
    pub(super) fn memory_config_change(&mut self) {
        let bus = self.shared.lock();
        let pending = bus.interrupt_status(Slot::Mem) & INTERRUPT_CONFIG_CHANGE != 0;
        if pending && self.irq.signal_slot(Slot::Mem) {
            bump(&mut self.report.slots[usize::from(Slot::Mem.index())].interrupts);
        }
    }

    /// Delivers frames the attached network backend already holds.
    ///
    /// The pass limit bounds one wakeup exactly as a queue notification is bounded, so a host
    /// that keeps the backend readable cannot starve the control channel.
    pub(super) fn net_frames(&mut self) {
        for _ in 0..PASS_LIMIT {
            let (exhausted, starved) = {
                let mut bus = self.shared.lock();
                let outcome = bus.deliver_inbound(Slot::Net, &self.memory, WORK_BUDGET);
                let starved = matches!(
                    outcome,
                    Ok(ServiceReport {
                        rx_starved: true,
                        ..
                    }) | Err(ServiceError::Transport(_))
                );
                let exhausted = finish_pass_locked(
                    &self.irq,
                    &mut self.report,
                    Slot::Net,
                    NET_RX_QUEUE,
                    outcome,
                );
                (exhausted, starved)
            };
            self.shared.notify_all();
            if starved {
                self.disarm_net_rx();
                return;
            }
            if !exhausted {
                return;
            }
        }
        // Work remains after PASS_LIMIT passes: net_rx stays armed as level-triggered
        // EventSet::IN so the next epoll_wait yields to other descriptors and resumes draining.
    }

    pub(super) fn queue_work(&mut self, token: u64) {
        let Some(index) = usize::try_from(token).ok() else {
            return;
        };
        let Some(entry) = self.notify.entries().get(index) else {
            return;
        };
        let (slot, queue) = (entry.slot, entry.queue);
        let _ignored = entry.fd.read();
        bump(&mut self.report.slots[usize::from(slot.index())].wakeups);
        let mut net_rx_starved = false;
        let mut hit_pass_limit = true;
        let is_block = matches!(slot, Slot::Root | Slot::Overlay | Slot::Volume);
        for _ in 0..PASS_LIMIT {
            let (exhausted, starved) = if is_block {
                let popped = {
                    let mut bus = self.shared.lock();
                    bus.pop_block_batch(slot, queue, &self.memory, WORK_BUDGET)
                };
                match popped {
                    Ok(Some(batch)) => {
                        let executed = batch.execute(
                            &self.memory,
                            &mut self.block_scratch,
                            &mut self.block_ranges,
                        );
                        let mut bus = self.shared.lock();
                        let outcome = bus.complete_block_batch(slot, &self.memory, executed);
                        let exhausted =
                            finish_pass_locked(&self.irq, &mut self.report, slot, queue, outcome);
                        (exhausted, false)
                    }
                    Ok(None) => {
                        let mut bus = self.shared.lock();
                        let outcome = bus.service(slot, queue, &self.memory, WORK_BUDGET);
                        let exhausted =
                            finish_pass_locked(&self.irq, &mut self.report, slot, queue, outcome);
                        (exhausted, false)
                    }
                    Err(error) => {
                        let exhausted = finish_pass_locked(
                            &self.irq,
                            &mut self.report,
                            slot,
                            queue,
                            Err(error),
                        );
                        (exhausted, false)
                    }
                }
            } else {
                let mut bus = self.shared.lock();
                let outcome = bus.service(slot, queue, &self.memory, WORK_BUDGET);
                let starved = matches!(
                    outcome,
                    Ok(ServiceReport {
                        rx_starved: true,
                        ..
                    }) | Err(ServiceError::Transport(_))
                );
                let exhausted =
                    finish_pass_locked(&self.irq, &mut self.report, slot, queue, outcome);
                (exhausted, starved)
            };
            self.shared.notify_all();
            net_rx_starved = starved;
            if !exhausted {
                hit_pass_limit = false;
                break;
            }
        }
        if slot == Slot::Net && queue == NET_RX_QUEUE {
            if net_rx_starved {
                self.disarm_net_rx();
            } else {
                self.arm_net_rx();
            }
        }
        if hit_pass_limit {
            // Work remains after the pass limit: re-arm and yield to the other descriptors.
            if let Some(entry) = self.notify.entries().get(index) {
                let _ignored = entry.fd.write(1);
            }
        }
    }
}

/// Signals the slot's interrupt while the bus lock is held so vCPU `InterruptAck` writes
/// cannot race between setting `interrupt_status` and asserting the edge irqfd.
fn finish_pass_locked(
    irq: &IrqLines,
    report: &mut EventLoopReport,
    slot: Slot,
    queue: u16,
    outcome: Result<ServiceReport, ServiceError>,
) -> bool {
    let activity = &mut report.slots[usize::from(slot.index())];
    if let Ok(service) = outcome {
        activity.completed = activity
            .completed
            .saturating_add(u64::from(service.completed));
        activity.rejected = activity
            .rejected
            .saturating_add(u64::from(service.rejected));
        if service.interrupt && irq.signal_slot(slot) {
            bump(&mut activity.interrupts);
        }
        service.exhausted
    } else {
        bump(&mut activity.faults);
        if report.first_fault.is_none() {
            report.first_fault = Some((slot, queue));
        }
        false
    }
}
