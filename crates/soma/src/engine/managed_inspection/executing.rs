//! Inspecting an Instance while its record says a command is running.

use crate::{Backend, SandboxLiveness, StateStore};

use super::unasked_machine;
use crate::engine::{
    Engine, InspectMachineRequest, MachineInspection, machine_state::ActiveMachine,
};

impl<B: Backend, S: StateStore> Engine<B, S> {
    /// What an Instance whose record says executing answers, unless its liveness is unknown.
    ///
    /// A machine host serves one call at a time, so asking it would wait for the command. The
    /// answer comes from the record and liveness alone, and observes no effective network.
    ///
    /// Known limitation: a record left executing by a process that died reads as ready too while
    /// its machine is up, until the next command, stop or destroy recovers it. Telling the two
    /// apart needs a turn [`StateStore`] can try without waiting.
    pub(super) fn while_executing(
        &mut self,
        request: &InspectMachineRequest,
        active: &ActiveMachine,
        fingerprint: &crate::RequestFingerprint,
    ) -> Option<MachineInspection> {
        let (state, lost) = match self.backend.liveness(&request.instance_id) {
            SandboxLiveness::Live => (crate::MachineState::Ready, false),
            SandboxLiveness::Absent => (crate::MachineState::Stopped, true),
            SandboxLiveness::Unknown => return None,
        };
        Some(unasked_machine(
            request,
            active,
            fingerprint.clone(),
            state,
            lost,
        ))
    }
}
