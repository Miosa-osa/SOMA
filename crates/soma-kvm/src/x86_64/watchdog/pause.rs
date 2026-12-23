//! Parallel, recoverable vCPU pause coordination for live checkpoint capture.

use std::{sync::mpsc::TryRecvError, time::Instant};

use super::{
    CANCELLATION_GRACE, Duration, JoinHandle, MachineError, MmioDispatch, Phase, Receiver,
    RecvTimeoutError, RunReport, VcpuFd, VcpuRun, WorkerEvent, finish, join_then, kick,
};

/// How often a still-running vCPU is re-kicked while waiting for it to leave `KVM_RUN`.
pub(super) const REKICK_INTERVAL: Duration = Duration::from_millis(50);
/// Poll slice when multiple vCPUs are still leaving `KVM_RUN` concurrently.
const POLL_INTERVAL: Duration = Duration::from_millis(1);

/// Result of attempting a recoverable pause on one [`VcpuRun`].
pub(crate) enum PauseOutcome {
    /// The worker exited and yielded its final report (paused cleanly or ended otherwise).
    Stopped(RunReport),
    /// The grace deadline elapsed before the worker claimed pause; the pause was aborted
    /// cleanly and the worker remains alive inside [`VcpuRun`].
    TimedOut(VcpuRun),
}

pub(super) enum Collected {
    Finished(
        Option<Box<MmioDispatch>>,
        Result<crate::x86_64::run::GuestExit, MachineError>,
        Option<VcpuFd>,
    ),
    Disconnected,
}

/// Kicks every vCPU concurrently and waits up to `grace` for all of them to leave `KVM_RUN`.
///
/// Any vCPU still inside `KVM_RUN` when `grace` expires has its pause aborted atomically via
/// [`super::PauseSignal::try_abort`] and is returned alive as [`PauseOutcome::TimedOut`] so a
/// live checkpoint caller can resume cleanly instead of aborting the process.
pub(crate) fn pause_all(vcpus: Vec<VcpuRun>, grace: Duration) -> Vec<PauseOutcome> {
    let mut pending: Vec<Option<VcpuRun>> = vcpus.into_iter().map(Some).collect();
    let mut outcomes: Vec<Option<PauseOutcome>> = (0..pending.len()).map(|_| None).collect();

    for (idx, slot) in pending.iter_mut().enumerate() {
        let Some(run) = slot.as_ref() else { continue };
        run.pause.request();
        if let Err(error) = kick::kick(run.worker(), run.signal) {
            let mut run = slot.take().expect("checked present");
            let report = collect_after_kick_error(run.take_worker(), &run.receiver, error);
            outcomes[idx] = Some(PauseOutcome::Stopped(report));
        }
    }

    let deadline = Instant::now() + grace;
    let mut last_kick = Instant::now();
    loop {
        let (first_pending, remaining_count) = drain_ready(&mut pending, &mut outcomes);
        let Some(wait_idx) = first_pending else { break };
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        if now.saturating_duration_since(last_kick) >= REKICK_INTERVAL {
            for run in pending.iter().flatten() {
                let _ignored = kick::kick(run.worker(), run.signal);
            }
            last_kick = Instant::now();
        }
        let until_deadline = deadline.saturating_duration_since(Instant::now());
        let until_rekick = REKICK_INTERVAL.saturating_sub(last_kick.elapsed());
        let mut wait = until_deadline.min(until_rekick);
        if remaining_count > 1 {
            wait = wait.min(POLL_INTERVAL);
        }
        if let Some(run) = pending[wait_idx].as_ref()
            && let Some(event) = recv_finished(worker_wait(&run.receiver, wait))
        {
            let mut run = pending[wait_idx].take().expect("checked present");
            let report = finish_collected(run.take_worker(), event);
            outcomes[wait_idx] = Some(PauseOutcome::Stopped(report));
        }
    }

    for (idx, slot) in pending.into_iter().enumerate() {
        if let Some(run) = slot {
            outcomes[idx] = Some(resolve_expired(run));
        }
    }
    outcomes
        .into_iter()
        .map(|outcome| outcome.expect("every vCPU resolved"))
        .collect()
}

fn drain_ready(
    pending: &mut [Option<VcpuRun>],
    outcomes: &mut [Option<PauseOutcome>],
) -> (Option<usize>, usize) {
    let mut first = None;
    let mut count = 0usize;
    for (idx, slot) in pending.iter_mut().enumerate() {
        let Some(run) = slot.as_ref() else { continue };
        let ready = match run.receiver.try_recv() {
            Ok(event) => Some(Ok(event)),
            Err(TryRecvError::Disconnected) => Some(Err(())),
            Err(TryRecvError::Empty) => None,
        };
        if let Some(event) = ready.and_then(|res| recv_finished(Some(res))) {
            let mut run = slot.take().expect("checked present");
            let report = finish_collected(run.take_worker(), event);
            outcomes[idx] = Some(PauseOutcome::Stopped(report));
        } else {
            first.get_or_insert(idx);
            count += 1;
        }
    }
    (first, count)
}

fn resolve_expired(mut run: VcpuRun) -> PauseOutcome {
    let ready = match run.receiver.try_recv() {
        Ok(event) => Some(Ok(event)),
        Err(TryRecvError::Disconnected) => Some(Err(())),
        Err(TryRecvError::Empty) => None,
    };
    if let Some(event) = ready.and_then(|res| recv_finished(Some(res))) {
        return PauseOutcome::Stopped(finish_collected(run.take_worker(), event));
    }
    if run.pause.try_abort() {
        return PauseOutcome::TimedOut(run);
    }
    // The worker already claimed `CLAIMED` and is returning `Ok(GuestExit::Paused)` now.
    let Some(event) = recv_finished(worker_wait(&run.receiver, CANCELLATION_GRACE)) else {
        std::process::abort();
    };
    PauseOutcome::Stopped(finish_collected(run.take_worker(), event))
}

pub(super) fn worker_wait(
    receiver: &Receiver<WorkerEvent>,
    wait: Duration,
) -> Option<Result<WorkerEvent, ()>> {
    match receiver.recv_timeout(wait) {
        Ok(event) => Some(Ok(event)),
        Err(RecvTimeoutError::Disconnected) => Some(Err(())),
        Err(RecvTimeoutError::Timeout) => None,
    }
}

pub(super) fn recv_finished(result: Option<Result<WorkerEvent, ()>>) -> Option<Collected> {
    match result? {
        Ok(WorkerEvent::Finished(mmio, result, vcpu)) => {
            Some(Collected::Finished(mmio, result, vcpu))
        }
        Ok(WorkerEvent::Ready) => std::process::abort(),
        Err(()) => Some(Collected::Disconnected),
    }
}

pub(super) fn finish_collected(worker: JoinHandle<()>, event: Collected) -> RunReport {
    match event {
        Collected::Finished(mmio, result, vcpu) => finish(worker, mmio, result, vcpu),
        Collected::Disconnected => join_then(worker, RunReport::lost(Phase::Join)),
    }
}

pub(super) fn collect_after_kick_error(
    worker: JoinHandle<()>,
    receiver: &Receiver<WorkerEvent>,
    error: MachineError,
) -> RunReport {
    match receiver.try_recv() {
        Ok(WorkerEvent::Finished(mmio, result, vcpu)) => finish(worker, mmio, result, vcpu),
        _ => join_then(
            worker,
            RunReport {
                mmio: None,
                result: Err(error),
                vcpu: None,
            },
        ),
    }
}
