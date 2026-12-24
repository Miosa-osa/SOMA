//! The suspension lifecycle on the KVM host, where the store is.

use soma::{LaunchSettlement, MachineLaunch, ManagedFailure, TerminalStatus};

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
        // Whether nothing can have run from this Suspension before the launch below.
        let mut first = true;
        if let Some(mark) = earlier {
            let takes_up = repeated && !mark.ran;
            match self.launched(&mark) {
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
        let launch = match self.engine.launch_machine(opened.launch(request)) {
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
    fn launched(&mut self, mark: &Mark) -> Launched {
        if mark.ran {
            return Launched::Yes;
        }
        let record = self
            .engine
            .launch_settlement(&mark.instance_id, &mark.operation_id);
        settled(mark, record.ok())
    }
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
/// A launch that began and failed says so with a failed receipt whose cleanup is complete. Any
/// other failure refused the launch before it was admitted.
fn left_nothing(failure: &ManagedFailure) -> bool {
    match failure {
        ManagedFailure::Operation(failure) => {
            let receipt = failure.receipt();
            receipt.terminal_status() == &TerminalStatus::Failed && receipt.cleanup().is_complete()
        }
        _ => true,
    }
}

fn busy() -> SuspensionFailure {
    SuspensionFailure::Managed(ManagedFailure::Backend(
        soma::BackendFailureKind::ResourceConflict,
    ))
}

#[cfg(test)]
mod tests;
