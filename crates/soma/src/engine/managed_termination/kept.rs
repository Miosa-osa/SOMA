//! The destroy of an Instance whose host may have to keep it.
//!
//! What a host publishes from a machine, such as a checkpoint, is restored from the Instance's
//! record, so a destroy of an Instance something was published from is recorded as a stop. A
//! capture takes no Instance turn, so one can publish until the machine is released. Whether the
//! Instance is kept is therefore asked where the end is recorded, once no machine is left that
//! could publish: after the release, or over a record that says nothing runs. Until then the
//! termination is a destroy like any other, claims and finishes what a destroy does, and one that
//! is interrupted is finished by the next destroy.

use crate::{Backend, StateStore};

use super::{admission::TerminationContext, mode::TerminationMode};
use crate::engine::{
    DestroyMachineRequest, Engine, MachineDestroy, ManagedFailure,
    machine_state::{DurableMachine, DurablePhase, TerminalBasis},
};

/// Says whether something its Instance's record is needed for has been published.
pub(super) type Keeps<'a> = dyn FnMut() -> Result<bool, ManagedFailure> + 'a;

impl TerminationContext {
    /// What the end of a destroy whose machine was released is recorded as, and what it answers.
    ///
    /// Until the release a capture could still publish. A listing that failed keeps the record,
    /// and is the destroy's answer once that record is written.
    pub(super) fn end_of_destroy(
        &mut self,
        instance_id: &crate::InstanceId,
        keeps: &mut Keeps<'_>,
    ) -> Result<(TerminationMode, Result<(), ManagedFailure>), ManagedFailure> {
        let answer = match keeps() {
            Ok(false) => return Ok((TerminationMode::Forced, Ok(()))),
            Ok(true) => Ok(()),
            Err(failure) => Err(failure),
        };
        let mode = TerminationMode::Graceful;
        let workload = self.active.workload().ok_or(ManagedFailure::StateStore(
            crate::StateStoreFailureKind::Corrupt,
        ))?;
        self.fingerprint = mode.fingerprint(workload, instance_id);
        Ok((mode, answer))
    }
}

impl<B: Backend, S: StateStore> Engine<B, S> {
    /// Force-destroys an exact managed Instance, and records it as stopped when `keeps` says that
    /// its record is still needed.
    ///
    /// `keeps` is asked before anything is ended, and its failure refuses the destroy. It is asked
    /// again once the machine is released, or when none was left, and that answer decides. When it
    /// fails then, the Instance is recorded as stopped and the failure is returned, so the destroy
    /// sent again asks once more. A launch left launching over a stopped record, or over an
    /// imported recovery, is rolled back before that, and a kept one stays launching and can
    /// never publish: the same launch sent again puts the earlier record back. The receipt's terminal status says which of the two was
    /// recorded.
    ///
    /// An Instance whose launch never published a machine is kept as well, for what an earlier
    /// machine of the same identity published. Its record is then that of the failed launch, the
    /// receipt says stopped, and once nothing is kept the destroy sent again ends it.
    ///
    /// # Errors
    ///
    /// Returns the failure of `keeps`, and otherwise what [`Self::destroy_machine`] does.
    pub fn destroy_machine_unless_kept(
        &mut self,
        request: DestroyMachineRequest,
        mut keeps: impl FnMut() -> Result<bool, ManagedFailure>,
    ) -> Result<MachineDestroy, ManagedFailure> {
        keeps()?;
        self.terminate_machine(
            request.operation_id,
            &request.instance_id,
            (TerminationMode::Forced, true),
            None,
            &mut keeps,
        )
        .map(|receipt| MachineDestroy { receipt })
    }
}

/// The termination that answers a destroy over the record of an Instance that has ended.
///
/// A kept Instance is answered as a stop is. A record that names a machine, or a launch that may
/// have built one, is a destroy's until the release: only then is `keeps` asked for it.
pub(super) fn unless_kept(
    mode: TerminationMode,
    stored: &DurableMachine,
    keeps: &mut Keeps<'_>,
) -> Result<TerminationMode, ManagedFailure> {
    let restorable = matches!(
        &stored.phase,
        DurablePhase::Terminal { basis, operation, .. }
            if *operation != crate::OperationKind::Destroy
                && matches!(**basis, TerminalBasis::Active { .. })
    );
    if matches!(mode, TerminationMode::Forced) && restorable && keeps()? {
        return Ok(TerminationMode::Graceful);
    }
    Ok(mode)
}
