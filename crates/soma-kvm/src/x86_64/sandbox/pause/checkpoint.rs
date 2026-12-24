//! Recoverable pause, so a busy vCPU never costs the machine a live checkpoint is taken of or one
//! its worker pauses on its own.

use std::{
    sync::atomic::Ordering,
    time::{Duration, Instant},
};

use super::{
    super::{PortBusHandle, Running, SandboxMachine},
    is_clean_pause,
};
use crate::x86_64::{
    error::{MachineError, Phase},
    event_loop::ParkedDevices,
    watchdog::{self, CANCELLATION_GRACE, PauseOutcome, RunContext, RunReport, VcpuRun},
};

/// Outcome of a recoverable pause attempt made before a live checkpoint.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::x86_64) enum PauseAttempt {
    /// Every vCPU and the device loop are parked cleanly for state capture.
    Paused,
    /// At least one vCPU did not leave `KVM_RUN` within `grace`, or the device thread did not
    /// finish the disk request it had begun; the pause was aborted before any state mutation and
    /// the source machine runs on in place.
    TimedOutResumed,
}

impl SandboxMachine {
    /// Stops guest execution as [`Self::pause`] does, or leaves the guest running.
    ///
    /// `false` is a vCPU that did not leave `KVM_RUN`, or a device thread that was still in a disk
    /// request of the host, within `grace`: the pause was taken back and the machine runs on. For
    /// the first [`Self::pause`] ends the process, and for the second it waits.
    ///
    /// # Errors
    ///
    /// Fails as [`Self::pause`] does, and when the guest could not be run on.
    pub fn try_pause(&self, grace: Duration) -> Result<bool, MachineError> {
        Ok(self.try_pause_for_checkpoint(grace)? == PauseAttempt::Paused)
    }

    /// Attempts a recoverable pause for live checkpoint capture.
    ///
    /// If the device thread does not stop within `grace`, it runs on and no vCPU is asked to stop.
    /// If any vCPU fails to leave `KVM_RUN` within what is left of it while every other vCPU
    /// paused cleanly, the pause is aborted before any state mutation, and the device loop and
    /// paused vCPUs resume in place. Either returns [`PauseAttempt::TimedOutResumed`], so the live
    /// session stays usable.
    pub(in crate::x86_64) fn try_pause_for_checkpoint(
        &self,
        grace: Duration,
    ) -> Result<PauseAttempt, MachineError> {
        let Some(running) = self.stage.borrow_mut().begin_pause()? else {
            return Ok(PauseAttempt::Paused);
        };
        let Running {
            context,
            vcpus,
            event_loop,
        } = running;
        let deadline = Instant::now() + grace;
        let devices = match event_loop.park_within(grace) {
            Ok(devices) => devices,
            // No vCPU was asked yet, so the guest runs on without anything to undo.
            Err(event_loop) => {
                *self.stage.borrow_mut() = super::Stage::Running(Running {
                    vcpus,
                    event_loop,
                    context,
                });
                return Ok(PauseAttempt::TimedOutResumed);
            }
        };
        // A slow device thread leaves the vCPUs what a cancelled one gets, and never nothing.
        let left = deadline.saturating_duration_since(Instant::now());
        let outcomes = watchdog::pause_all(vcpus, left.max(CANCELLATION_GRACE.min(grace)));
        let any_timed_out = outcomes
            .iter()
            .any(|outcome| matches!(outcome, PauseOutcome::TimedOut(_)));
        let all_stopped_clean = outcomes.iter().all(|outcome| match outcome {
            PauseOutcome::Stopped(report) => is_clean_pause(report),
            PauseOutcome::TimedOut(_) => true,
        });
        if any_timed_out
            && all_stopped_clean
            && !outcomes.is_empty()
            && devices.is_some()
            && let Some(ports) = self.ports.clone()
        {
            let parked = devices.expect("checked present");
            self.resume_aborted_pause(context, parked, &ports, outcomes)?;
            return Ok(PauseAttempt::TimedOutResumed);
        }
        let mut reports = Vec::with_capacity(outcomes.len());
        let mut every = devices.is_some() && !outcomes.is_empty();
        for outcome in outcomes {
            let report = match outcome {
                PauseOutcome::Stopped(report) => report,
                PauseOutcome::TimedOut(run) => run.pause(CANCELLATION_GRACE),
            };
            every &= is_clean_pause(&report);
            reports.push(report);
        }
        self.store_paused(context, devices, reports, every)?;
        Ok(PauseAttempt::Paused)
    }

    fn resume_aborted_pause(
        &self,
        context: RunContext,
        parked: ParkedDevices,
        ports: &PortBusHandle,
        outcomes: Vec<PauseOutcome>,
    ) -> Result<(), MachineError> {
        let stop_timed_out = |items: std::vec::IntoIter<PauseOutcome>| {
            for item in items {
                if let PauseOutcome::TimedOut(run) = item {
                    let _ignored = run.pause(CANCELLATION_GRACE);
                }
            }
        };
        let event_loop = match parked.resume() {
            Ok(event_loop) => event_loop,
            Err(failure) => {
                stop_timed_out(outcomes.into_iter());
                return Err(self.abandon_devices(*failure));
            }
        };
        self.finished.store(false, Ordering::Release);
        let mut resumed = Vec::with_capacity(outcomes.len());
        let mut iter = outcomes.into_iter();
        while let Some(outcome) = iter.next() {
            let next = match outcome {
                PauseOutcome::TimedOut(run) => Ok(run),
                PauseOutcome::Stopped(RunReport {
                    vcpu: Some(vcpu),
                    mmio: Some(dispatch),
                    ..
                }) => VcpuRun::resume(&context, vcpu, ports, dispatch, &self.exits).map_err(
                    |report| {
                        report.result.err().unwrap_or_else(|| {
                            MachineError::invalid(Phase::Run, "vCPU failed to resume after pause")
                        })
                    },
                ),
                PauseOutcome::Stopped(_) => Err(MachineError::invalid(
                    Phase::Run,
                    "aborted checkpoint pause lost a vCPU",
                )),
            };
            match next {
                Ok(run) => resumed.push(run),
                Err(error) => {
                    for run in resumed {
                        let _ignored = run.pause(CANCELLATION_GRACE);
                    }
                    stop_timed_out(iter);
                    self.discard_devices(event_loop);
                    return Err(error);
                }
            }
        }
        *self.stage.borrow_mut() = super::Stage::Running(Running {
            vcpus: resumed,
            event_loop,
            context,
        });
        self.wake_devices();
        Ok(())
    }
}
