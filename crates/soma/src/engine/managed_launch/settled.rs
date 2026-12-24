//! What a durable record says became of its Instance's launch, for a caller that started one
//! and did not live to read its answer.

use crate::{Backend, InstanceId, OperationId, OperationKind, StateStore};

use super::{Engine, ManagedFailure};
use crate::engine::machine_state::{ActiveMachine, DurableMachine, DurablePhase, TerminalBasis};

/// What became of one launch of an Instance, as the Instance's durable record tells it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LaunchSettlement {
    /// The store holds no record of the Instance: no launch of it was admitted, or its record has
    /// since been released.
    NoRecord,
    /// The launch produced a machine that ran, whether or not it still does.
    Ran,
    /// The launch itself ended in failure with its cleanup complete, and holds nothing on the
    /// host. It is the launch's own recorded end that says so, never the absence of a machine,
    /// and only of a launch that was not admitted over an earlier attempt of itself.
    ///
    /// What never ran is a machine a caller was answered with: none was published, and no
    /// command, filesystem call or terminal call reached one. It does not say that no guest
    /// executed. The record keeps neither the failure nor how far the backend had come, so a
    /// launch the backend refused before it built anything, one whose guest booted and then
    /// failed its readiness, and one the backend answered and the engine then refused all
    /// settle here once their cleanup is complete.
    NeverRan,
    /// The record cannot say. The launch is in flight, or was left unfinished, or was destroyed
    /// before it finished, or failed and has not released what it took, or failed when it was
    /// sent again over an attempt whose outcome was never recorded, or the record is of another
    /// launch of the same Instance and keeps nothing of this one.
    Unsettled,
}

/// Whether `record` tells of the launch operation `launch` without saying that it never ran.
///
/// A launch admitted over such a record rolls back or replaces what the earlier attempt left,
/// which may have been a machine that ran, so its own failure must not settle the operation as
/// one that never ran. Only a failure of the launch that was itself admitted over nothing of
/// the kind says that.
pub(super) fn leaves_launch_unknown(record: &DurableMachine, launch: &OperationId) -> bool {
    match &record.phase {
        DurablePhase::Launching { intent, .. } => &intent.operation_id == launch,
        DurablePhase::Active { active }
        | DurablePhase::Executing { active, .. }
        | DurablePhase::Terminating { active, .. } => {
            active.launch_receipt.operation_id() == launch
        }
        DurablePhase::Terminal {
            basis, operation, ..
        } => match basis.as_ref() {
            TerminalBasis::Active { active } => active.launch_receipt.operation_id() == launch,
            TerminalBasis::Launch { intent, relaunched } => {
                &intent.operation_id == launch
                    && (*relaunched || *operation != OperationKind::Launch)
            }
        },
        DurablePhase::Recovery { .. } => false,
    }
}

impl<B: Backend, S: StateStore> Engine<B, S> {
    /// Reads what became of the launch `launch` of `instance` from the Instance's durable record.
    ///
    /// A record says a machine ran only of the launch that its machine's launch receipt names,
    /// and says a launch never ran only of the launch whose intent it holds and whose own failure
    /// ended it; see [`LaunchSettlement::NeverRan`] for how little that says of the guest. A
    /// record left launching, or destroyed while launching, answers
    /// [`LaunchSettlement::Unsettled`] whatever the backend says of its host now: the backend may
    /// have built and run the machine before the record could say so. The same launch sent again
    /// over such a record rolls that machine back, so when the repeat fails its record is marked
    /// and answers [`LaunchSettlement::Unsettled`] too, and a repeat refused for want of a
    /// prepared machine leaves the record launching instead of releasing it. Only the repeat
    /// that produces a machine settles such a launch, as [`LaunchSettlement::Ran`]. A record of any
    /// other launch of the same Instance answers [`LaunchSettlement::Unsettled`]: a launch over a
    /// stopped record that failed puts the stopped record back, and that record tells of the
    /// machine stopped before it, not of the launch that failed.
    ///
    /// The record keeps one launch. Once another launch of the Instance replaced it, or it was
    /// released, nothing here tells what the earlier launch did.
    ///
    /// # Errors
    ///
    /// Returns the durable-store failure if the record cannot be read.
    pub fn launch_settlement(
        &mut self,
        instance: &InstanceId,
        launch: &OperationId,
    ) -> Result<LaunchSettlement, ManagedFailure> {
        let Some(stored) = self.load_machine(instance)? else {
            return Ok(LaunchSettlement::NoRecord);
        };
        let ran = |active: &ActiveMachine| {
            if active.launch_receipt.operation_id() == launch {
                LaunchSettlement::Ran
            } else {
                LaunchSettlement::Unsettled
            }
        };
        Ok(match &stored.machine.phase {
            DurablePhase::Active { active }
            | DurablePhase::Executing { active, .. }
            | DurablePhase::Terminating { active, .. } => ran(active),
            // Another launch over the record this one's machine was stopped into.
            DurablePhase::Launching {
                prior_stop: Some(stopped),
                ..
            } => match &stopped.phase {
                DurablePhase::Terminal { basis, .. } => match basis.as_ref() {
                    TerminalBasis::Active { active } => ran(active),
                    TerminalBasis::Launch { .. } => LaunchSettlement::Unsettled,
                },
                _ => LaunchSettlement::Unsettled,
            },
            // A record left launching does not say whether its machine ran. The record is
            // written before the backend is asked and published only after it answered, so a
            // launch whose publishing write failed, or whose process died after the backend
            // answered, leaves this same record over a machine that ran. That the machine's host
            // is gone now says nothing of whether it ever was there. The same launch sent again,
            // or a destroy, moves the record on, and neither moves it to "never ran".
            DurablePhase::Launching { .. } | DurablePhase::Recovery { .. } => {
                LaunchSettlement::Unsettled
            }
            DurablePhase::Terminal {
                basis,
                operation,
                receipt,
                ..
            } => match basis.as_ref() {
                TerminalBasis::Active { active } => ran(active),
                // Only the launch's own failure says it never ran. A destroy over a record left
                // launching rolled back whatever was there, which may have been a machine that
                // ran, and is recorded from the same intent. So did the admission of a launch
                // sent again over an attempt of itself, which marks the failure it then records.
                TerminalBasis::Launch { intent, relaunched }
                    if !*relaunched
                        && *operation == OperationKind::Launch
                        && &intent.operation_id == launch
                        && receipt.cleanup().is_complete() =>
                {
                    LaunchSettlement::NeverRan
                }
                TerminalBasis::Launch { .. } => LaunchSettlement::Unsettled,
            },
        })
    }
}
