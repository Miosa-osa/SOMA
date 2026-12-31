//! Ending a machine whose create, restore or fork failed, or has nobody waiting for it any more.

use soma::{
    DestroyMachineRequest, FailurePhase, ManagedFailure, ManagedStateError, RunFailureKind,
};

use crate::{
    facade::SandboxFacade,
    runner::{ids::SandboxId, sandboxes::Sandboxes},
    wire::operation_id,
};

use super::{Runner, failure_code};

/// Takes down a machine whose create request went away before it finished being built.
///
/// Nobody was told the sandbox's id, and its record ends with this launch. A machine no
/// record reaches is never listed, never destroyed and never accounted for, and its host does
/// not end it for being idle, so one whose destroy fails here is left to [`Runner::end_strays`].
/// Returns the code the launch that built it reports.
pub(super) fn abandoned_launch(
    facade: &mut dyn SandboxFacade,
    sandboxes: &Sandboxes,
    id: &SandboxId,
) -> &'static str {
    let outcome = take_down(facade, sandboxes, id);
    eprintln!("soma-api: runner launch {id} was abandoned while its machine was built; {outcome}");
    "create_abandoned"
}

/// Takes down the machine a failed launch may have left, when no record of `id` will end it.
///
/// Most launches that fail have released what they built, and nothing is asked for those.
pub(super) fn failed_launch(
    facade: &mut dyn SandboxFacade,
    sandboxes: &Sandboxes,
    id: &SandboxId,
    failure: &ManagedFailure,
) {
    if may_have_left_a_machine(failure) {
        let outcome = take_down(facade, sandboxes, id);
        eprintln!("soma-api: runner launch {id} failed and may have left its machine; {outcome}");
    }
}

/// What a restore or a fork that failed does about its machine: nothing when `id` is recorded, as
/// its record ends the machine, and [`failed_launch`] when it is only `reserved` or gone.
pub(super) fn unrecorded_failure(
    sandboxes: &Sandboxes,
    id: &SandboxId,
    reserved: bool,
) -> impl for<'a> FnOnce(&mut (dyn SandboxFacade + 'a), &ManagedFailure) {
    move |facade, failure| {
        if reserved || !sandboxes.stands(id) {
            failed_launch(facade, sandboxes, id, failure);
        }
    }
}

/// Whether a launch that failed so may still have its machine: the store did not take the record
/// of one that was built, or its rollback did not finish.
///
/// A store failure that carries no receipt came before anything was built. A restore refused so
/// may have found its sandbox running, which is not this launch's to end.
fn may_have_left_a_machine(failure: &ManagedFailure) -> bool {
    let ManagedFailure::Operation(run) = failure else {
        return false;
    };
    matches!(
        run.kind(),
        RunFailureKind::StateStore { .. }
            | RunFailureKind::CleanupIncomplete
            | RunFailureKind::Backend {
                phase: FailurePhase::Cleanup,
                ..
            }
    )
}

/// Destroys the machine, or leaves it to the sweep, and says which: the log tells what happened
/// to it, not what was hoped for.
fn take_down(facade: &mut dyn SandboxFacade, sandboxes: &Sandboxes, id: &SandboxId) -> String {
    match destroy(facade, id) {
        Ok(()) => "the machine was destroyed".to_owned(),
        Err(code) => {
            sandboxes.left_running(id);
            format!("destroying the machine failed and is tried again: {code}")
        }
    }
}

fn destroy(facade: &mut dyn SandboxFacade, id: &SandboxId) -> Result<(), &'static str> {
    let instance = id.instance_id().ok_or("invalid_instance_id")?;
    let operation = operation_id(None).map_err(|_| "operation_id_rejected")?;
    match facade.destroy(DestroyMachineRequest::new(operation, instance.clone())) {
        Ok(_) => {
            let _ignored = crate::retention::TerminalRecords::release(facade, &instance);
            Ok(())
        }
        // One the state store does not know is already gone.
        Err(ManagedFailure::State(ManagedStateError::MachineNotFound)) => Ok(()),
        Err(failure) => Err(failure_code(&failure)),
    }
}

impl Runner {
    /// Asks again for the end of every machine whose destroy failed in [`take_down`].
    pub(in crate::runner) async fn end_strays(&self) {
        for id in self.sandboxes.strays() {
            let stray = id.clone();
            let ended = self
                .backend
                .call(move |facade| destroy(facade, &stray))
                .await;
            if matches!(ended, Ok((Ok(()), _))) {
                eprintln!("soma-api: runner ended the machine left of {id}");
                self.sandboxes.stray_gone(&id);
            }
        }
    }
}
