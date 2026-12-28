//! Ending a machine whose create, restore or fork has nobody waiting for it any more.

use soma::{DestroyMachineRequest, ManagedFailure, ManagedStateError};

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
    // The log says what happened to the machine, not what was hoped for.
    let outcome = match destroy(facade, id) {
        Ok(()) => "the machine was destroyed".to_owned(),
        Err(code) => {
            sandboxes.left_running(id);
            format!("destroying the machine failed and is tried again: {code}")
        }
    };
    eprintln!("soma-api: runner launch {id} was abandoned while its machine was built; {outcome}");
    "create_abandoned"
}

fn destroy(facade: &mut dyn SandboxFacade, id: &SandboxId) -> Result<(), &'static str> {
    let instance = id.instance_id().ok_or("invalid_instance_id")?;
    let operation = operation_id(None).map_err(|_| "operation_id_rejected")?;
    match facade.destroy(DestroyMachineRequest::new(operation, instance)) {
        // One the state store does not know is already gone.
        Ok(_) | Err(ManagedFailure::State(ManagedStateError::MachineNotFound)) => Ok(()),
        Err(failure) => Err(failure_code(&failure)),
    }
}

impl Runner {
    /// Asks again for the end of every machine whose destroy failed in [`abandoned_launch`].
    pub(super) async fn end_strays(&self) {
        for id in self.sandboxes.strays() {
            let stray = id.clone();
            let ended = self
                .backend
                .call(move |facade| destroy(facade, &stray))
                .await;
            if matches!(ended, Ok((Ok(()), _))) {
                eprintln!("soma-api: runner ended the abandoned machine of {id}");
                self.sandboxes.stray_gone(&id);
            }
        }
    }
}
