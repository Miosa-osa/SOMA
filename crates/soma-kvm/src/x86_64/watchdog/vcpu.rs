//! One vCPU's run thread: start, resume, wait for and pause it under its deadline.
//!
//! A [`VcpuRun`] that is dropped without being waited for or paused stops its vCPU first. A
//! detached thread would keep executing the guest over memory its machine is about to unmap, so
//! no path, however it failed, may let go of one while it can still enter `KVM_RUN`.

use std::time::Instant;

use super::{
    Arc, CANCELLATION_GRACE, Control, Duration, ExitLedger, JoinHandle, MachineError, MmioDispatch,
    PauseSignal, Phase, PortBusHandle, Receiver, RecvTimeoutError, RunContext, RunReport,
    STARTUP_GRACE, VcpuFd, WorkerEvent, cancel, finish, join_then, kick, mpsc,
    pause::{
        REKICK_INTERVAL, collect_after_kick_error, finish_collected, recv_finished, worker_wait,
    },
    thread, worker_main,
};

/// One vCPU thread that has entered `KVM_RUN` with its interrupt mask installed.
///
/// The [`RunContext`] it was started under must outlive it: stopping a vCPU kicks it, and the
/// kick is only harmless while that context holds the process-wide handler.
pub(crate) struct VcpuRun {
    /// The thread, until it is joined.
    worker: Option<JoinHandle<()>>,
    pub(super) receiver: Receiver<WorkerEvent>,
    pub(super) signal: libc::c_int,
    pub(super) pause: Arc<PauseSignal>,
}

impl VcpuRun {
    /// Starts one worker thread and waits until it has entered its run mask.
    ///
    /// # Errors
    ///
    /// Returns a report carrying the bus and dispatcher when the thread could not start; a
    /// worker that neither reports readiness nor finishes within the startup grace aborts
    /// the process because its run mask state is unknown.
    pub(crate) fn start(
        context: &RunContext,
        vcpu: VcpuFd,
        bus: &PortBusHandle,
        mmio: Option<MmioDispatch>,
        sentinel: Option<Vec<u8>>,
        ledger: &Arc<ExitLedger>,
    ) -> Result<Self, RunReport> {
        Self::spawn(
            context,
            vcpu,
            bus,
            mmio.map(Box::new),
            sentinel,
            ledger,
            true,
        )
    }

    pub(crate) fn resume(
        context: &RunContext,
        vcpu: VcpuFd,
        bus: &PortBusHandle,
        mmio: Box<MmioDispatch>,
        ledger: &Arc<ExitLedger>,
    ) -> Result<Self, RunReport> {
        Self::spawn(context, vcpu, bus, Some(mmio), None, ledger, false)
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "startup and resident vCPUs use the same bounded worker"
    )]
    fn spawn(
        context: &RunContext,
        vcpu: VcpuFd,
        bus: &PortBusHandle,
        mmio: Option<Box<MmioDispatch>>,
        sentinel: Option<Vec<u8>>,
        ledger: &Arc<ExitLedger>,
        configure_kvm_mask: bool,
    ) -> Result<Self, RunReport> {
        let signal = context.signal;
        let (sender, receiver) = mpsc::sync_channel(2);
        let pause = Arc::new(PauseSignal::new());
        let worker_pause = Arc::clone(&pause);
        let worker_ledger = Arc::clone(ledger);
        let worker_bus = bus.clone();
        let worker = match thread::Builder::new()
            .name("soma-kvm-vcpu".to_owned())
            .spawn(move || {
                worker_main(
                    vcpu,
                    &worker_bus,
                    mmio,
                    sentinel.as_deref(),
                    &Control {
                        signal,
                        configure_kvm_mask,
                        pause: &worker_pause,
                        sender: &sender,
                        ledger: &worker_ledger,
                    },
                );
            }) {
            Ok(worker) => worker,
            Err(error) => {
                return Err(RunReport {
                    mmio: None,
                    result: Err(MachineError::io(Phase::Run, &error)),
                    vcpu: None,
                });
            }
        };
        match receiver.recv_timeout(STARTUP_GRACE) {
            Ok(WorkerEvent::Ready) => Ok(Self {
                worker: Some(worker),
                receiver,
                signal,
                pause,
            }),
            Ok(WorkerEvent::Finished(mmio, result, vcpu)) => {
                Err(finish(worker, mmio, result, vcpu))
            }
            Err(RecvTimeoutError::Disconnected) => {
                Err(join_then(worker, RunReport::lost(Phase::Run)))
            }
            // The worker's KVM_RUN mask may not be installed, so neither a kick nor a return is safe.
            Err(RecvTimeoutError::Timeout) => std::process::abort(),
        }
    }

    /// The thread, to kick it.
    pub(super) fn worker(&self) -> &JoinHandle<()> {
        self.worker.as_ref().expect("a vCPU run holds its thread")
    }

    /// The thread, to join it; whoever takes it owns stopping the vCPU from then on.
    pub(super) fn take_worker(&mut self) -> JoinHandle<()> {
        self.worker.take().expect("a vCPU run holds its thread")
    }

    /// Waits for this vCPU to stop, kicking it out of `KVM_RUN` after `timeout`.
    pub(crate) fn wait(mut self, timeout: Duration) -> RunReport {
        let worker = self.take_worker();
        match self.receiver.recv_timeout(timeout) {
            Ok(WorkerEvent::Finished(mmio, result, vcpu)) => finish(worker, mmio, result, vcpu),
            Ok(WorkerEvent::Ready) => std::process::abort(),
            Err(RecvTimeoutError::Disconnected) => join_then(worker, RunReport::lost(Phase::Run)),
            Err(RecvTimeoutError::Timeout) => {
                cancel(worker, &self.receiver, self.signal, &self.pause)
            }
        }
    }

    /// Kicks this vCPU out of `KVM_RUN` at a safe point and reclaims its descriptor.
    ///
    /// A worker that neither reports nor disconnects within `grace` may still own a live
    /// vCPU, so the process aborts rather than releasing guest memory underneath it.
    pub(crate) fn pause(mut self, grace: Duration) -> RunReport {
        self.stop(grace)
    }

    fn stop(&mut self, grace: Duration) -> RunReport {
        let worker = self.take_worker();
        self.pause.request();
        if let Err(error) = kick::kick(&worker, self.signal) {
            return collect_after_kick_error(worker, &self.receiver, error);
        }
        let deadline = Instant::now() + grace;
        loop {
            let wait = deadline
                .saturating_duration_since(Instant::now())
                .min(REKICK_INTERVAL);
            if let Some(report) = recv_finished(worker_wait(&self.receiver, wait)) {
                return finish_collected(worker, report);
            }
            if Instant::now() >= deadline {
                std::process::abort();
            }
            let _ignored = kick::kick(&worker, self.signal);
        }
    }
}

impl Drop for VcpuRun {
    fn drop(&mut self) {
        if self.worker.is_some() {
            // The report carries the vCPU descriptor a pause hands back, released here.
            drop(self.stop(CANCELLATION_GRACE));
        }
    }
}
