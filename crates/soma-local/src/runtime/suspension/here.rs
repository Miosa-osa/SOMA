//! The suspension lifecycle on the KVM host, where the store is.

use soma::{
    MachineLaunch, ManagedFailure, SandboxLiveness, SandboxPhase, TerminalStatus, UnreadableRecord,
    WorkloadEvidence,
};

use super::super::LocalRuntime;
use crate::{
    ResumeRequest, SuspendRequest, Suspended, SuspensionFailure,
    suspension::{Mark, Suspensions, begin_sweeping, engine_request},
};

/// What became of a launch whose resume died before it could say.
enum Launched {
    /// No Instance runs or ran from the Suspension.
    No,
    /// An Instance did, so the Suspension is spent.
    Yes,
    /// Its record cannot tell yet.
    Unsettled,
}

/// Settles what a crash left in the suspension store, and keeps it swept from here on.
pub(in crate::runtime) fn recover(runtime: &mut LocalRuntime) {
    let suspensions = Suspensions::at(&runtime.state_root);
    for (mut claim, mark) in suspensions.interrupted() {
        let settled = match runtime.launched(&mark) {
            Launched::No => claim.clear().map_err(|error| error.to_string()),
            Launched::Yes => suspensions.destroy_claimed(claim),
            Launched::Unsettled => continue,
        };
        if let Err(error) = settled {
            eprintln!("soma: an interrupted resume could not be settled: {error}");
        }
    }
    begin_sweeping(&runtime.state_root);
}

impl LocalRuntime {
    /// Reads one managed Machine into a sealed Suspension and ends it (ADR 0034).
    pub(super) fn suspend_here(
        &mut self,
        request: &SuspendRequest,
    ) -> Result<Suspended, SuspensionFailure> {
        let started = std::time::Instant::now();
        let suspensions = Suspensions::at(&self.state_root);
        let (id, staging) = suspensions
            .stage()
            .map_err(|error| SuspensionFailure::Store(error.to_string()))?;
        let suspended = self
            .engine
            .suspend_machine(&engine_request(request, staging.path()))?;
        // A read that started and failed ends the Instance with a Failed receipt: the machine is
        // gone and there is nothing to seal.
        if suspended.receipt().terminal_status() != &TerminalStatus::Suspended {
            return Err(SuspensionFailure::Lost(Box::new(
                suspended.receipt().clone(),
            )));
        }
        let read = started.elapsed();
        let sealed = suspensions.seal(id, &staging, request, suspended.receipt());
        eprintln!(
            "soma: suspension of {} read in {} ms, sealed in {} ms",
            request.instance_id.as_str(),
            read.as_millis(),
            started.elapsed().saturating_sub(read).as_millis()
        );
        sealed
    }

    /// Resumes a Suspension as a new managed Machine, then destroys the Suspension.
    ///
    /// One Suspension resumes once: a second Instance from the same members would share a private
    /// head's history and every secret the first one held. The claim keeps every other caller out
    /// for the whole of it, and the mark keeps a later one out if this process does not finish.
    pub(super) fn resume_here(
        &mut self,
        request: &ResumeRequest,
    ) -> Result<MachineLaunch, SuspensionFailure> {
        let store = |error: std::io::Error| SuspensionFailure::Store(error.to_string());
        let suspensions = Suspensions::at(&self.state_root);
        let mut claim = suspensions.claim_for(request)?;
        let earlier = claim.mark().map_err(store)?;
        // The same resume asked for again takes up its own launch, which the engine replays or
        // finishes. Any other first needs to know that no Instance came of the earlier one.
        let repeated = earlier.as_ref().is_some_and(|mark| mark.is_for(request));
        if let Some(mark) = earlier.filter(|mark| mark.ran || !mark.is_for(request)) {
            match self.launched(&mark) {
                Launched::No => {}
                Launched::Yes => {
                    suspensions
                        .destroy_claimed(claim)
                        .map_err(SuspensionFailure::Store)?;
                    return Err(SuspensionFailure::Unknown);
                }
                Launched::Unsettled => return Err(busy()),
            }
        }
        let opened = suspensions.open(&claim, request)?;
        // A repeated resume keeps the mark it has: rewriting it could lose it to a crash while the
        // earlier attempt's Instance runs.
        if !repeated {
            claim.write(&Mark::of(request)).map_err(store)?;
        }
        let launch = match self.engine.launch_machine(opened.launch(request)) {
            Ok(launch) => launch,
            Err(failure) => {
                if left_nothing(&failure, repeated) {
                    claim.clear().map_err(store)?;
                }
                return Err(failure.into());
            }
        };
        // The Instance runs, and its caller needs the answer whatever happens to the Suspension.
        // One that could not be destroyed stays marked as spent, and the sweep tries again.
        if let Err(error) = claim
            .mark_ran()
            .map_err(|error| error.to_string())
            .and_then(|()| suspensions.destroy_claimed(claim))
        {
            eprintln!("soma: a resumed suspension could not be destroyed yet: {error}");
        }
        Ok(launch)
    }

    /// Destroys a Suspension without resuming it.
    pub(super) fn destroy_here(&self, suspension_id: &str) -> Result<(), SuspensionFailure> {
        Suspensions::at(&self.state_root).destroy(suspension_id)
    }

    /// Reads from the Instance's own record whether the marked launch produced it.
    ///
    /// The record is written before the launch and stays until the Instance is released, so none
    /// at all means the launch never began.
    fn launched(&mut self, mark: &Mark) -> Launched {
        if mark.ran {
            return Launched::Yes;
        }
        let Ok(listing) = self.engine.list_machines_reporting_unreadable() else {
            return Launched::Unsettled;
        };
        let (entries, unreadable) = listing.into_parts();
        if unreadable
            .iter()
            .map(UnreadableRecord::instance_id)
            .any(|instance| instance == &mark.instance_id)
        {
            return Launched::Unsettled;
        }
        match entries
            .iter()
            .find(|entry| entry.instance_id() == &mark.instance_id)
        {
            Some(entry) if entry.phase() != SandboxPhase::Launching => Launched::Yes,
            // Its host died before the launch was recorded, and took the Instance with it.
            Some(entry) if entry.liveness() == SandboxLiveness::Absent => Launched::No,
            Some(_) => Launched::Unsettled,
            // A record that lists nothing has ended, and it may have run before it did.
            None if self.state_root.join(mark.instance_id.as_str()).exists() => Launched::Yes,
            None => Launched::No,
        }
    }
}

/// Whether a failed launch is known to have left no Instance behind it.
///
/// `repeated` says an earlier attempt at the same resume came before, in which case a refusal that
/// never reached a launch says nothing about what that attempt left.
fn left_nothing(failure: &ManagedFailure, repeated: bool) -> bool {
    match failure {
        ManagedFailure::Operation(failure) => {
            let receipt = failure.receipt();
            receipt.terminal_status() == &TerminalStatus::Failed
                && receipt.cleanup().is_complete()
                && (!repeated || matches!(receipt.workload(), WorkloadEvidence::Resolved { .. }))
        }
        _ => !repeated,
    }
}

fn busy() -> SuspensionFailure {
    SuspensionFailure::Managed(ManagedFailure::Backend(
        soma::BackendFailureKind::ResourceConflict,
    ))
}
