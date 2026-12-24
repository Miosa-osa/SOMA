//! The suspension's read of the machine, and the record written as it begins.

use std::{cell::RefCell, path::Path};

use crate::{Backend, StateStore, SuspendObservation, SuspendRequest};

use super::{super::Engine, admission::TerminationContext, mode::TerminationMode};

impl<B: Backend, S: StateStore> Engine<B, S> {
    /// Has the backend read the machine, recording that it is being suspended once the backend says
    /// that nothing is left to wait for. A suspension whose process dies before that leaves an
    /// Instance whose record says it runs, as it does.
    pub(super) fn read_machine(
        &mut self,
        operation_id: &crate::OperationId,
        instance_id: &crate::InstanceId,
        staging: &Path,
        admission: &mut TerminationContext,
    ) -> Result<SuspendObservation, crate::BackendFailure> {
        let suspending = admission
            .terminating(operation_id, instance_id, TerminationMode::Suspend)
            .encode();
        let recorded = RefCell::new((&mut self.state, &mut admission.revision));
        let begin = || {
            let (state, revision) = &mut *recorded.borrow_mut();
            let written = suspending
                .clone()
                .and_then(|record| state.compare_exchange(instance_id, **revision, record));
            written.is_ok_and(|now| {
                **revision = now;
                true
            })
        };
        let request = SuspendRequest::new(operation_id, instance_id, staging, &begin);
        self.backend.suspend(request)
    }
}
