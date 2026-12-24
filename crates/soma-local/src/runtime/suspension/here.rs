//! The suspension lifecycle on the KVM host, where the store is.

use std::io::ErrorKind;

use soma::{
    Backend, Engine, FailurePhase, LaunchSettlement, MachineLaunch, ManagedFailure,
    ManagedStateError, RunFailureKind, StateStore, StateStoreFailureKind, TerminalStatus,
    WorkloadEvidence,
};
use soma_hostd::SuspensionId;

use super::super::LocalRuntime;
use crate::{
    ResumeRequest, SuspendRequest, Suspended, SuspensionFailure,
    suspension::{
        Mark, Suspensions, begin_sweeping, engine_request, not_suspended, now_unix, suspension_id,
    },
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
    settle_interrupted(&mut runtime.engine, &suspensions);
    begin_sweeping(&runtime.state_root);
}

impl LocalRuntime {
    /// Reads one managed Machine into a sealed Suspension and ends it (ADR 0034).
    pub(super) fn suspend_here(
        &mut self,
        request: &SuspendRequest,
    ) -> Result<Suspended, SuspensionFailure> {
        suspend(
            &mut self.engine,
            &Suspensions::at(&self.state_root),
            request,
        )
    }

    /// Resumes a Suspension as a new managed Machine, then destroys the Suspension.
    pub(super) fn resume_here(
        &mut self,
        request: &ResumeRequest,
    ) -> Result<MachineLaunch, SuspensionFailure> {
        resume(
            &mut self.engine,
            &Suspensions::at(&self.state_root),
            request,
        )
    }

    /// Destroys a Suspension without resuming it.
    pub(super) fn destroy_here(&self, suspension_id: &str) -> Result<(), SuspensionFailure> {
        Suspensions::at(&self.state_root).destroy(suspension_id)
    }
}

fn store(error: impl std::fmt::Display) -> SuspensionFailure {
    SuspensionFailure::Store(error.to_string())
}

fn settle_interrupted<B: Backend, S: StateStore>(
    engine: &mut Engine<B, S>,
    suspensions: &Suspensions,
) {
    for (mut claim, mark) in suspensions.interrupted() {
        let settled = match launched(engine, claim.id(), &mark) {
            Launched::No => claim.clear().map_err(|error| error.to_string()),
            Launched::Yes => suspensions.destroy_claimed(claim),
            Launched::Unsettled => continue,
        };
        if let Err(error) = settled {
            eprintln!("soma: an interrupted resume could not be settled: {error}");
        }
    }
}

/// Suspends an Instance, or answers the suspension that already did under the same operation.
///
/// The Suspension's identity follows from the request, so a caller that lost the answer sends the
/// request again and is told what the first attempt sealed.
fn suspend<B: Backend, S: StateStore>(
    engine: &mut Engine<B, S>,
    suspensions: &Suspensions,
    request: &SuspendRequest,
) -> Result<Suspended, SuspensionFailure> {
    let started = std::time::Instant::now();
    let id = suspension_id(request);
    // Held to the end, so an attempt still under way is neither disturbed nor read as over.
    let staging = suspensions.stage(id).map_err(|error| {
        if error.kind() == ErrorKind::WouldBlock {
            SuspensionFailure::Managed(ManagedFailure::StateStore(StateStoreFailureKind::Conflict))
        } else {
            store(error)
        }
    })?;
    if let Some(receipt) = engine.suspension_receipt(&request.instance_id, &request.operation_id)? {
        ended_suspended(&receipt)?;
        return suspensions.sealed(id, request, &receipt, now_unix());
    }
    // The Instance was launched again and the operation used again, while the Suspension the pair
    // named before is still here. Nothing is read: its members would have nowhere to go.
    if suspensions.uses(id).map_err(store)? {
        return Err(ManagedFailure::State(ManagedStateError::OperationConflict).into());
    }
    // The seal comes after the machine is gone, so a host that could not carry one out refuses now.
    let host_profile = suspensions.ready()?;
    let suspended = engine
        .suspend_machine(&engine_request(request, staging.path()))
        .map_err(not_suspended)?;
    ended_suspended(suspended.receipt())?;
    let read = started.elapsed();
    let sealed = suspensions.seal(id, &staging, request, (suspended.receipt(), host_profile));
    eprintln!(
        "soma: suspension of {} read in {} ms, sealed in {} ms",
        request.instance_id.as_str(),
        read.as_millis(),
        started.elapsed().saturating_sub(read).as_millis()
    );
    sealed
}

/// A read that started and failed ends the Instance with a Failed receipt: the machine is gone and
/// there is nothing to seal.
fn ended_suspended(receipt: &soma::ExecutionReceipt) -> Result<(), SuspensionFailure> {
    if receipt.terminal_status() == &TerminalStatus::Suspended {
        Ok(())
    } else {
        Err(SuspensionFailure::Lost(Box::new(receipt.clone())))
    }
}

/// Resumes a Suspension as a new managed Machine, then destroys the Suspension.
///
/// One Suspension resumes once: a second Instance from the same members would share a private
/// head's history and every secret the first one held. The claim keeps every other caller out
/// for the whole of it, and the mark keeps a later one out if this process does not finish.
fn resume<B: Backend, S: StateStore>(
    engine: &mut Engine<B, S>,
    suspensions: &Suspensions,
    request: &ResumeRequest,
) -> Result<MachineLaunch, SuspensionFailure> {
    let mut claim = suspensions.claim_for(request)?;
    let earlier = claim.mark().map_err(store)?;
    // The same resume asked for again takes up its own launch, which the engine replays or
    // finishes, or refuses once it produced a machine this request does not exactly repeat. Any
    // other first needs to know that no Instance came of the earlier one.
    let repeated = earlier.as_ref().is_some_and(|mark| mark.is_for(request));
    // Whether nothing can have run from this Suspension before the launch below.
    let mut first = true;
    if let Some(mark) = earlier {
        let takes_up = repeated && !mark.ran;
        match launched(engine, claim.id(), &mark) {
            Launched::No => {}
            Launched::Yes if takes_up => first = false,
            Launched::Unsettled if takes_up => {
                // Written before the repeat can leave a record of its own: that record will
                // tell of the repeat, and must never be read as telling of the attempt
                // before it.
                if !mark.unsure {
                    claim.mark_unsure().map_err(store)?;
                }
                first = false;
            }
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
    let launch = match engine.launch_machine(opened.launch(request)) {
        Ok(launch) => launch,
        Err(failure) => {
            // Only the failure of a launch nothing came before says the Suspension is whole.
            // After an attempt of unknown end, only a machine settles the resume.
            if first && left_nothing(&failure) {
                claim.clear().map_err(store)?;
            }
            return Err(failure.into());
        }
    };
    // The Instance runs, and its caller needs the answer whatever happens to the Suspension.
    // One that could not be destroyed stays marked as spent, and the sweep tries again. When that
    // note could not be written this is the only attempt before another resume or its expiry.
    if let Err(error) = claim.mark_ran() {
        eprintln!("soma: a resumed suspension could not be marked as spent: {error}");
    }
    if let Err(error) = suspensions.destroy_claimed(claim) {
        eprintln!("soma: a resumed suspension could not be destroyed yet: {error}");
    }
    Ok(launch)
}

/// Reads from the Instance's own record whether the marked launch produced it from `id`.
fn launched<B: Backend, S: StateStore>(
    engine: &mut Engine<B, S>,
    id: SuspensionId,
    mark: &Mark,
) -> Launched {
    if mark.ran {
        return Launched::Yes;
    }
    let record = engine.resume_settlement(&mark.instance_id, &mark.operation_id, &id.hex());
    settled(mark, record.ok())
}

/// What a mark and its Instance's record, when one could be read, say of the marked launch.
///
/// The mark is written before the launch and cleared when the launch is known to have left
/// nothing, so a mark that is still there belongs to a launch nobody saw the end of. Only its
/// record can then say the Suspension is whole, and only one way: the launch's own failure ended
/// it with its cleanup complete, and no earlier attempt of the same resume went unsettled before
/// that record was written.
///
/// No record at all does not say it. The launch may never have been admitted, or it ran, was left
/// launching by a publishing write that failed, was destroyed, and had its record released, and
/// nothing tells those apart. A record left launching, or destroyed while launching, does not say
/// whether its machine ran, and a record of any other launch of the same identity says nothing of
/// the marked one. For all of those the Suspension is kept and answers every other resume as busy
/// until the same resume is sent again and produces a machine, or the Suspension is destroyed or
/// expires (ADR 0105).
fn settled(mark: &Mark, record: Option<LaunchSettlement>) -> Launched {
    match record {
        _ if mark.ran => Launched::Yes,
        Some(LaunchSettlement::Ran) => Launched::Yes,
        Some(LaunchSettlement::NeverRan) if !mark.unsure => Launched::No,
        Some(
            LaunchSettlement::NeverRan | LaunchSettlement::NoRecord | LaunchSettlement::Unsettled,
        )
        | None => Launched::Unsettled,
    }
}

/// Whether the failure of a launch that nothing came before left no Instance behind it.
///
/// A launch the backend was asked for and refused says so with a failed receipt whose cleanup is
/// complete. One the backend answered with a machine ran a guest from the Suspension's memory,
/// whatever then kept the machine from being published, so it never says so. Any other failure
/// refused the launch before the backend was asked for a machine.
fn left_nothing(failure: &ManagedFailure) -> bool {
    match failure {
        ManagedFailure::Operation(failure) => {
            let receipt = failure.receipt();
            matches!(receipt.workload(), WorkloadEvidence::Unresolved { .. })
                || (receipt.terminal_status() == &TerminalStatus::Failed
                    && receipt.cleanup().is_complete()
                    && refused_by_the_backend(failure.kind()))
        }
        ManagedFailure::State(_)
        | ManagedFailure::StateStore(_)
        | ManagedFailure::ReplayUnavailable(_)
        | ManagedFailure::Backend(_) => true,
    }
}

/// Whether a failed launch is one the backend itself failed. A store failure is not: it takes the
/// place of whatever failed the launch.
const fn refused_by_the_backend(kind: RunFailureKind) -> bool {
    match kind {
        RunFailureKind::Backend { phase, .. } => {
            matches!(phase, FailurePhase::Resolution | FailurePhase::Launch)
        }
        RunFailureKind::LaunchClaimed
        | RunFailureKind::ObservationMismatch
        | RunFailureKind::StateStore { .. }
        | RunFailureKind::CleanupIncomplete
        | RunFailureKind::TimedOut
        | RunFailureKind::OutputLimitExceeded
        | RunFailureKind::Interrupted
        | RunFailureKind::SpawnFailed { .. } => false,
    }
}

fn busy() -> SuspensionFailure {
    SuspensionFailure::Managed(ManagedFailure::Backend(
        soma::BackendFailureKind::ResourceConflict,
    ))
}

#[cfg(test)]
mod tests;
