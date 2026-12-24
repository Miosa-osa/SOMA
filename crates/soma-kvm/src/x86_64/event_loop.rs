//! The single device thread: epoll over every queue-notify ioeventfd, the host-work eventfd,
//! and the stop eventfd; bounded servicing of the shared bus; irqfd signalling.
//!
//! One wakeup services at most `WORK_BUDGET` chains per pass and at most `PASS_LIMIT` passes
//! before it re-arms its own eventfd and yields, so a guest that keeps a queue full cannot
//! monopolise the thread or starve the control channel.
//!
//! An attached network backend is watched here too. The guest notifies the receive queue only
//! when it posts buffers, so without this registration a frame that arrived from the host would
//! wait for a notification the guest has no reason to send, and every reply to guest traffic
//! would stall. The registration is level triggered so bursts larger than `PASS_LIMIT * WORK_BUDGET`
//! never lose an edge and stall; when delivery cannot drain the backend (driver inactive, link down,
//! or receive ring empty), the worker temporarily removes `net_rx` from epoll to avoid busy-spinning
//! and re-arms it on the next receive-queue notification or host wakeup.

use std::{
    io,
    os::fd::{AsRawFd as _, RawFd},
    sync::{Arc, mpsc},
    thread::{self, JoinHandle},
    time::Duration,
};

use vmm_sys_util::{
    epoll::{ControlOperation, Epoll, EpollEvent, EventSet},
    eventfd::EventFd,
};

use super::{devices::SharedBus, events::IrqLines, events::NotifyFds, memory::SharedRam};
use crate::virtio::{
    INTERRUPT_CONFIG_CHANGE, NET_RX_QUEUE, SLOT_COUNT, ServiceError, ServiceReport, Slot,
};
#[cfg(test)]
mod tests;
mod worker;
use worker::Worker;

const WORK_BUDGET: u32 = 64;
const PASS_LIMIT: u32 = 8;
const TOKEN_STOP: u64 = u64::MAX;
const TOKEN_HOST_WORK: u64 = u64::MAX - 1;
const TOKEN_NET_RX: u64 = u64::MAX - 2;

/// Bounded per-slot counts of what the device thread did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SlotActivity {
    pub wakeups: u64,
    pub completed: u64,
    pub interrupts: u64,
    pub rejected: u64,
    pub faults: u64,
}

/// What the device thread did, returned when it is joined.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EventLoopReport {
    pub slots: [SlotActivity; SLOT_COUNT],
    pub host_wakeups: u64,
    pub first_fault: Option<(Slot, u16)>,
}

fn bump(counter: &mut u64) {
    *counter = counter.saturating_add(1);
}

/// The eventfds assigned to one VM's device bus.
pub(crate) struct DeviceRoutes {
    pub(crate) notify: NotifyFds,
    pub(crate) irq: IrqLines,
}

/// A device loop that could not start, with the routes it would have served.
///
/// The routes do not hold the VM they are registered with, so they cannot deregister themselves.
/// They are handed back instead of being closed while still registered, and whoever owns the VM
/// deregisters them.
pub(crate) struct StartFailure {
    pub(crate) error: io::Error,
    pub(crate) routes: DeviceRoutes,
}

impl StartFailure {
    fn of(error: io::Error, worker: Worker) -> Self {
        let Worker { notify, irq, .. } = worker;
        Self {
            error,
            routes: DeviceRoutes { notify, irq },
        }
    }
}

/// The running device thread and the descriptor that stops it.
pub(crate) struct EventLoop {
    worker: Option<JoinHandle<Result<Worker, mpsc::RecvError>>>,
    /// Asks the thread to stop. The thread takes the request by reading it, so whoever reads it
    /// first decides: the thread stops, or a caller that asked has taken its request back.
    stop: Arc<EventFd>,
    /// Closes when the thread has ended.
    ended: mpsc::Receiver<()>,
}

/// A quiescent device loop retaining its queue registrations and epoll instance.
pub(crate) struct ParkedDevices {
    worker: Worker,
}

impl ParkedDevices {
    pub(crate) fn resume(self) -> Result<EventLoop, Box<StartFailure>> {
        // The previous thread took the request that stopped it, unless it ended for another reason.
        let _ignored = self.worker.stop.read();
        EventLoop::start_worker(self.worker)
    }

    pub(crate) fn release(self) -> (EventLoopReport, NotifyFds, IrqLines) {
        (self.worker.report, self.worker.notify, self.worker.irq)
    }
}

impl EventLoop {
    /// Registers every descriptor with a fresh epoll instance and starts the thread.
    pub(crate) fn spawn(
        shared: Arc<SharedBus>,
        memory: SharedRam,
        routes: DeviceRoutes,
        host_work: EventFd,
        net_rx: Option<RawFd>,
    ) -> Result<Self, Box<StartFailure>> {
        let (stop, epoll) = match Self::watch(&routes.notify, &host_work, net_rx) {
            Ok(watched) => watched,
            Err(error) => return Err(Box::new(StartFailure { error, routes })),
        };
        let DeviceRoutes { notify, irq } = routes;
        let worker = Worker {
            shared,
            memory,
            notify,
            irq,
            host_work,
            stop: Arc::new(stop),
            epoll,
            net_rx,
            net_rx_armed: net_rx.is_some(),
            report: EventLoopReport::default(),
            block_scratch: Vec::new(),
            block_ranges: Vec::new(),
        };
        Self::start_worker(worker)
    }

    /// Creates the stop descriptor and an epoll instance watching everything the thread serves.
    fn watch(
        notify: &NotifyFds,
        host_work: &EventFd,
        net_rx: Option<RawFd>,
    ) -> io::Result<(EventFd, Epoll)> {
        let stop = EventFd::new(libc::EFD_NONBLOCK)?;
        let epoll = Epoll::new()?;
        for (index, entry) in notify.entries().iter().enumerate() {
            let token = u64::try_from(index).map_err(|_| io::Error::other("token overflow"))?;
            epoll.ctl(
                ControlOperation::Add,
                entry.fd.as_raw_fd(),
                EpollEvent::new(EventSet::IN, token),
            )?;
        }
        epoll.ctl(
            ControlOperation::Add,
            host_work.as_raw_fd(),
            EpollEvent::new(EventSet::IN, TOKEN_HOST_WORK),
        )?;
        if let Some(net_rx) = net_rx {
            epoll.ctl(
                ControlOperation::Add,
                net_rx,
                EpollEvent::new(EventSet::IN, TOKEN_NET_RX),
            )?;
        }
        epoll.ctl(
            ControlOperation::Add,
            stop.as_raw_fd(),
            EpollEvent::new(EventSet::IN, TOKEN_STOP),
        )?;
        Ok((stop, epoll))
    }

    fn start_worker(worker: Worker) -> Result<Self, Box<StartFailure>> {
        let stop = Arc::clone(&worker.stop);
        let (running, ended) = mpsc::channel();
        // The worker is handed over once the thread exists, so a thread that could not be
        // created has not taken the routes with it.
        let (hand, taken) = mpsc::sync_channel(1);
        let spawned = thread::Builder::new()
            .name("soma-kvm-devices".to_owned())
            .spawn(move || {
                let _running: mpsc::Sender<()> = running;
                taken.recv().map(Worker::run)
            });
        let handle = match spawned {
            Ok(handle) => handle,
            Err(error) => return Err(Box::new(StartFailure::of(error, worker))),
        };
        if let Err(mpsc::SendError(worker)) = hand.send(worker) {
            let error = io::Error::other("the device thread ended before it started");
            return Err(Box::new(StartFailure::of(error, worker)));
        }
        Ok(Self {
            worker: Some(handle),
            stop,
            ended,
        })
    }

    /// Joins the thread while retaining the resources it can resume with.
    pub(crate) fn park(mut self) -> Option<ParkedDevices> {
        let _ignored = self.stop.write(1);
        let worker = self.worker.take()?.join().ok()?.ok()?;
        Some(ParkedDevices { worker })
    }

    /// Parks as [`Self::park`] does, or gives the running loop back when `grace` passes first.
    ///
    /// The thread cannot leave a disk request it has begun, and a flush lasts as long as the
    /// host's own disk takes. One that is given back runs on as if it had never been asked.
    pub(crate) fn park_within(self, grace: Duration) -> Result<Option<ParkedDevices>, Self> {
        let _ignored = self.stop.write(1);
        // Nothing is ever sent, so only the end of the thread ends this wait early.
        if self.ended.recv_timeout(grace) == Err(mpsc::RecvTimeoutError::Timeout)
            && self.stop.read().is_ok()
        {
            return Err(self);
        }
        // The thread has ended, or has taken the request and is ending.
        Ok(self.park())
    }

    /// Stops the thread and returns its report together with the descriptors it owned.
    pub(crate) fn stop(self) -> Option<(EventLoopReport, NotifyFds, IrqLines)> {
        self.park().map(ParkedDevices::release)
    }
}

impl Drop for EventLoop {
    fn drop(&mut self) {
        if let Some(worker) = self.worker.take() {
            let _ignored = self.stop.write(1);
            let _ignored = worker.join();
        }
    }
}
