//! Answering a resume that is sent again after it spent its Suspension.

use soma::{Backend, Engine, OperationId, StateStore};

use crate::{EarlierResume, SuspensionFailure, runtime::LocalRuntime, suspension::Suspensions};

impl LocalRuntime {
    pub(super) fn earlier_resume_here(
        &mut self,
        suspension_id: &str,
        operation: &OperationId,
    ) -> Result<Option<EarlierResume>, SuspensionFailure> {
        earlier(
            &mut self.engine,
            &Suspensions::at(&self.state_root),
            suspension_id,
            operation,
        )
    }
}

/// What the resume `operation` of the Suspension `id` came to, as far as this host remembers it.
pub(super) fn earlier<B: Backend, S: StateStore>(
    engine: &mut Engine<B, S>,
    suspensions: &Suspensions,
    id: &str,
    operation: &OperationId,
) -> Result<Option<EarlierResume>, SuspensionFailure> {
    let taken = suspensions
        .taken_by(id, operation)
        .map_err(|error| SuspensionFailure::Store(error.to_string()))?;
    let Some(taken) = taken else {
        return Ok(None);
    };
    let receipt = engine.resumed_receipt(&taken.instance_id, operation, id)?;
    Ok(Some(EarlierResume {
        instance_id: taken.instance_id,
        tenant: taken.tenant,
        receipt,
    }))
}
