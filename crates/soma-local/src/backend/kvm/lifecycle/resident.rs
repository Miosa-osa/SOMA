//! The resident operations a process performs against the machine it holds.

use soma::{
    BackendFailureKind, CleanupDisposition, CleanupEvidence, CleanupMethod, CleanupReason,
    EffectiveNetwork, InstanceId, MachineState, NetworkCleanupEvidence, SandboxLiveness,
};
use soma_guest::GuestCommand;

use crate::backend::kvm::{KvmBackend, host};

use super::super::evidence::command_status;
use super::{Force, Ran, lookup};

impl KvmBackend {
    /// Ends the launch of the machine this process holds, once its caller has been answered.
    ///
    /// Released before that, a machine a fork made takes the volume copied for it along: nobody
    /// was told of the copy, and the same child would be given it again with the guest's writes.
    pub(in crate::backend::kvm) fn launch_answered(&mut self) {
        if let Some(live) = &mut self.live {
            live.held.keep_clone();
        }
    }

    /// Runs one bounded command over the authenticated session this process holds.
    pub(in crate::backend::kvm) fn execute_resident(
        &mut self,
        instance: &InstanceId,
        command: GuestCommand,
    ) -> Result<Ran, BackendFailureKind> {
        let live = self.running_for(instance)?;
        let completed = live.held.execute(command)?;
        let status = command_status(completed.status).ok_or(BackendFailureKind::GuestFailure)?;
        Ok((status, completed.stdout, completed.stderr))
    }

    /// Runs one bounded command like [`Self::execute_resident`], reporting each output chunk to
    /// `sink` while it runs.
    pub(in crate::backend::kvm) fn execute_resident_streaming(
        &mut self,
        instance: &InstanceId,
        command: GuestCommand,
        sink: soma::OutputSink<'_>,
    ) -> Result<Ran, BackendFailureKind> {
        let live = self.running_for(instance)?;
        let completed = live.held.execute_streaming(command, sink)?;
        let status = command_status(completed.status).ok_or(BackendFailureKind::GuestFailure)?;
        Ok((status, completed.stdout, completed.stderr))
    }

    /// Dials `port` on the guest of the sandbox this process is driving.
    pub(in crate::backend::kvm) fn connect_resident(
        &mut self,
        instance: &InstanceId,
        port: u16,
    ) -> Result<std::os::fd::OwnedFd, crate::TunnelFailure> {
        use crate::TunnelFailure::{NotFound, Unavailable};
        let live = self.addressed(instance, NotFound, Unavailable)?;
        if live.paused {
            return Err(Unavailable);
        }
        live.egress.connect_guest(port)
    }

    pub(in crate::backend::kvm) fn pause_resident(
        &mut self,
        instance: &InstanceId,
    ) -> Result<(), crate::PauseFailure> {
        use crate::PauseFailure::{NotFound, Unavailable};
        let live = self.addressed(instance, NotFound, Unavailable)?;
        live.held.pause().map_err(|_| Unavailable)?;
        live.paused = true;
        Ok(())
    }

    pub(in crate::backend::kvm) fn resume_resident(
        &mut self,
        instance: &InstanceId,
    ) -> Result<(), crate::ResumeFailure> {
        use crate::PauseFailure::{NotFound, Unavailable};
        let live = self.addressed(instance, NotFound, Unavailable)?;
        live.held.resume().map_err(|error| {
            eprintln!("soma: resident resume refused: {error:?}");
            Unavailable
        })?;
        live.paused = false;
        Ok(())
    }

    pub(in crate::backend::kvm) fn checkpoint_resident(
        &mut self,
        instance: &InstanceId,
        operation: &soma::OperationId,
    ) -> Result<crate::CheckpointReceipt, crate::CheckpointFailure> {
        use crate::CheckpointFailure::{NotFound, Unconfirmed};
        let live = self.addressed(instance, NotFound, Unconfirmed)?;
        // The checkpoint records the launch policy, but it cannot restore a window's
        // current posture or deadline. Capture must refuse before it can publish state
        // that a later fixed-policy restore might reopen.
        if live.windowed {
            return Err(crate::CheckpointFailure::Unsupported);
        }
        super::super::checkpoint::require_room(instance, operation, live.memory_mib)?;
        self.capture_at_boot_memory(instance, |backend| {
            let live = backend.addressed(instance, NotFound, Unconfirmed)?;
            super::super::checkpoint::perform(
                &mut live.held,
                instance,
                &live.generation,
                operation,
                live.checkpoint_source,
                live.paused,
            )
        })
    }

    /// Reports the state of the sandbox this process is driving.
    pub(in crate::backend::kvm) fn inspect_resident(
        &mut self,
        instance: &InstanceId,
    ) -> Result<(MachineState, EffectiveNetwork), BackendFailureKind> {
        // A sandbox this Backend is not driving cannot be observed, and reporting it as stopped
        // would claim knowledge of a machine this process never owned.
        let Some(live) = self.live.as_ref().filter(|live| &live.instance == instance) else {
            return Err(self.absent_kind(instance));
        };
        // One that ended, and one whose worker gave no answer and is not asked again.
        if !live.held.is_usable() || !live.held.worker_alive() {
            return Err(BackendFailureKind::Unavailable);
        }
        let network = live.network.clone();
        let state = if live.paused {
            MachineState::Paused
        } else {
            MachineState::Ready
        };
        Ok((state, network))
    }

    /// Releases everything this process holds for the Instance, the way the caller asked.
    ///
    /// A graceful stop asks the guest to shut down and waits for it. A forced destroy does not
    /// ask: it ends the sandbox thread, which finishes the machine on its way out. The two are
    /// separate paths rather than one path with a flag inside it, because the method a caller is
    /// told about has to be the one that actually happened.
    pub(in crate::backend::kvm) fn cleanup_resident(
        &mut self,
        instance: &InstanceId,
        force: Force,
    ) -> Result<CleanupEvidence, BackendFailureKind> {
        // Cleanup is idempotent, but an Instance this Backend never owned is a different fact
        // from one it owned and released.
        let Some(mut live) = self.take_live(instance) else {
            return self.release_unowned(instance);
        };
        if !matches!(force, Force::ToStartAgain) {
            super::super::scratch_volume::remove(instance);
        }
        let forced = !matches!(force, Force::OnlyIfTheGuestWillNotLeave);
        let released = live.held.release(instance, forced, self.jail.as_ref());
        // The lease is released whether or not the guest shut down cleanly. A machine that is
        // gone has no use for a namespace, a TAP, an address lease, or a port mapping, and
        // leaving them behind is the failure that compounds fastest across many sandboxes.
        let network = self.give_back(instance, &mut live.egress);
        let method = match released {
            Ok(method) => method,
            Err(unproven) => {
                // Only a jail that could not be proven killed, reaped and removed ends here, so
                // the worker, its memory and its volume lock may still exist. This Backend keeps
                // the Instance, as a machine that answers nothing, and the Host keeps its record:
                // the next cleanup finds it here and tries the teardown again, where finding
                // nothing would release the pool slot and the capacity to another launch and
                // erase the one durable trace of a teardown nobody proved (SOMA#218).
                live.held = unproven;
                self.live = Some(live);
                return Err(BackendFailureKind::CleanupFailure);
            }
        };
        // The machine is gone, so the Host must stop owning the Instance that named it. A
        // record left behind is a leak only reconciliation could find, and an ownership the
        // Host could not prove ended must not be reported as a complete cleanup.
        if !self.ownership.release(instance)? {
            return Err(BackendFailureKind::CleanupFailure);
        }
        // The machine, its memory mapping, the private overlay head, and the Instance authority
        // are all owned by the sandbox thread and released when it ends.
        Ok(CleanupEvidence::new(
            CleanupDisposition::Complete,
            CleanupDisposition::Complete,
            CleanupDisposition::Complete,
            network,
            CleanupDisposition::Complete,
        )
        .with_method(method))
    }

    /// Releases the machine as `reason` calls for, wherever it is held.
    pub(in crate::backend::kvm) fn release_for(
        &mut self,
        instance: &InstanceId,
        reason: CleanupReason,
    ) -> Result<CleanupEvidence, BackendFailureKind> {
        if self.rolls_back_nothing(instance, reason) {
            return Ok(lookup::not_owned_evidence());
        }
        // Rollback and uncertain command cleanup require a forced receipt, whatever the guest does.
        let force = match reason {
            CleanupReason::ForcedDestroy
            | CleanupReason::Suspended
            | CleanupReason::Rollback
            | CleanupReason::UncertainCommandTermination => Force::Immediately,
            CleanupReason::RunCompleted | CleanupReason::GracefulStop => {
                Force::OnlyIfTheGuestWillNotLeave
            }
        };
        let forced = matches!(force, Force::Immediately);
        let evidence = match self.hosted_directory() {
            None => self.cleanup_resident(instance, force),
            Some(directory) => self.release_hosted(&directory, instance, forced),
        }?;
        // The machine's holder names how the machine ended, which can have been decided by an
        // earlier request, and a machine host can be of an older build than this process. The
        // record of a destroy can only be read back with a forced end, and a stop that had to
        // use force is one that asked first, so the method is named here for this request.
        let method = match (reason, evidence.method()) {
            (_, CleanupMethod::GracefulThenForced) if forced => CleanupMethod::Forced,
            (CleanupReason::GracefulStop, CleanupMethod::Forced) => {
                CleanupMethod::GracefulThenForced
            }
            (_, method) => method,
        };
        Ok(evidence.with_method(method))
    }

    /// Releases an Instance through the machine host that serves it, or without one.
    ///
    /// A host that saw its machine end by itself may leave with this request unanswered, and then
    /// there is nobody left to ask.
    pub(in crate::backend::kvm) fn release_hosted(
        &mut self,
        directory: &std::path::Path,
        instance: &InstanceId,
        forced: bool,
    ) -> Result<CleanupEvidence, BackendFailureKind> {
        host::cleanup(directory, instance, forced).or_else(|failure| {
            if host::liveness(directory, instance) == SandboxLiveness::Absent {
                self.release_unserved(directory, instance, forced)
            } else {
                Err(Self::host_kind(failure))
            }
        })
    }

    /// Releases an Instance that no machine host answers for.
    ///
    /// A process still in the host's live cgroup, or a jail a host left unproven, is a machine
    /// nobody can address; calling it released would let a second one take its identity. A host
    /// on its way out is given time to leave, a forced cleanup ends one that does not, and a
    /// recorded jail is reclaimed. What cannot be proven gone fails the cleanup, every time it
    /// is asked for.
    pub(in crate::backend::kvm) fn release_unserved(
        &mut self,
        directory: &std::path::Path,
        instance: &InstanceId,
        forced: bool,
    ) -> Result<CleanupEvidence, BackendFailureKind> {
        if !host::gone(directory, instance, forced, self.jail.as_ref()) {
            return Err(BackendFailureKind::CleanupFailure);
        }
        // A host removes its machine's scratch disk when it releases the machine, and one that
        // was killed never did.
        super::super::scratch_volume::remove(instance);
        self.release_unowned(instance)
    }

    /// Ends what can be ended for an Instance this process holds no machine for.
    ///
    /// Every disposition but the network's stays `NotOwned` because that is what happened: this
    /// process held no machine, no memory, no head, and no guest authority. Only the Host
    /// Runtime's ownership of the identity is ended, and the network of a machine this process
    /// has already released is asked for again.
    pub(in crate::backend::kvm) fn release_unowned(
        &mut self,
        instance: &InstanceId,
    ) -> Result<CleanupEvidence, BackendFailureKind> {
        let network = self.settle_network(instance);
        // An ownership the Host could not prove ended is not a cleanup of anything.
        if !self.ownership.release(instance)? {
            return Err(BackendFailureKind::CleanupFailure);
        }
        let evidence = lookup::not_owned_evidence();
        Ok(match network {
            CleanupDisposition::NotOwned => evidence,
            asked => evidence.with_network(NetworkCleanupEvidence::uniform(asked)),
        })
    }
}

#[cfg(test)]
mod unproven_tests;
