//! The Instance turn a launch holds from its admission to its answer.
//!
//! A launch writes its record before it asks the backend for a machine and publishes the machine
//! only after the backend answered. A destroy that read the record in between rolled back a
//! machine that was not built yet, recorded the Instance as destroyed, and left the machine the
//! backend then built running under no record. So a launch holds the turn a destroy waits for:
//! a destroy that finds a record left launching while it holds the turn knows the process that
//! launched it is gone, exactly as it knows of a record left executing (SOMA#243).
//!
//! A launch never waits behind a machine or another launch. A command may hold the turn for a
//! day, and a create of an identity that is in use is answered at once, as it was before a
//! launch took the turn. Over the record of an Instance that has ended, whoever holds the turn
//! is reading that record, replacing it, or asking the host for a release that is still owed, so
//! there a launch waits [`ENDED_WAIT`] at most for the holder to let go, and was admitted before
//! a launch took the turn at all.

use std::time::{Duration, Instant};

use crate::{Backend, InstanceTurn, OperationKind, StateStore};

use super::admission::LaunchAdmission;
use crate::engine::{
    Engine, LaunchMachineRequest, ManagedFailure, ManagedStateError,
    machine_state::{DurablePhase, LaunchIntent, TerminalBasis},
    managed::ReplayEvidence,
    managed_state::store_failure,
};

/// How long a launch waits for the turn over the record of an Instance that has ended.
const ENDED_WAIT: Duration = Duration::from_secs(2);

/// How long that wait goes between two reads of the record.
const ENDED_CHECK: Duration = Duration::from_millis(20);

impl<B: Backend, S: StateStore> Engine<B, S> {
    /// Takes the Instance turn for a launch, or answers the launch from the record another
    /// operation holds the turn over.
    ///
    /// Nothing is written or released without the turn. A repeat of the launch that produced the
    /// active machine is replayed, and so is the failure of the launch that just recorded it,
    /// unless it is a resume.
    /// A launch still in flight under the same intent answers
    /// [`ManagedStateError::RecoveryRequired`], which a caller asks again after; rolling it back,
    /// as the repeat of a launch left by a dead process does, would release the machine a live
    /// launch is building. An Instance whose turn is held while the store has no record of it
    /// answers the same: a launch takes the turn before it writes its record and may release the
    /// record before it lets the turn go, so the holder may be this very launch, and whatever
    /// it is will have settled when the caller asks again.
    ///
    /// The record of an Instance that has ended, or of an imported recovery, is no answer by
    /// itself. A command, a filesystem call or a terminal call sent to such an Instance holds
    /// the turn for the one read that refuses it, and a destroy for the one write that records
    /// it, so a start or a create that met either was refused as a conflict nobody retries. The
    /// launch waits for that holder instead, reading the record again every [`ENDED_CHECK`], and
    /// answers [`ManagedStateError::RecoveryRequired`] when the turn is still held after
    /// [`ENDED_WAIT`]: the record did not refuse it, so the caller asks again.
    ///
    /// The turn is asked for through [`StateStore::turn_within`], so a store that keeps that
    /// method's default makes a launch wait behind whatever holds the Instance.
    ///
    /// # Errors
    ///
    /// Returns the store's failure, or the refusal a launch without the turn is answered with.
    pub(super) fn launch_turn(
        &mut self,
        request: &LaunchMachineRequest,
        intent: &LaunchIntent,
        restores: bool,
    ) -> Result<Result<InstanceTurn, LaunchAdmission>, ManagedFailure> {
        let started = Instant::now();
        let mut wait = Duration::ZERO;
        loop {
            if let Some(turn) = self
                .state
                .turn_within(&request.instance_id, wait)
                .map_err(store_failure)?
            {
                return Ok(Ok(turn));
            }
            if let Some(answer) = self.held_answer(request, intent, restores)? {
                return answer.map(Err);
            }
            if started.elapsed() >= ENDED_WAIT {
                return Err(ManagedFailure::State(ManagedStateError::RecoveryRequired));
            }
            wait = ENDED_CHECK;
        }
    }

    /// What the record answers a launch that could not take the turn, or `None` when the record
    /// is of an Instance that has ended and whoever holds the turn is about to let it go.
    fn held_answer(
        &mut self,
        request: &LaunchMachineRequest,
        intent: &LaunchIntent,
        restores: bool,
    ) -> Result<Option<Result<LaunchAdmission, ManagedFailure>>, ManagedFailure> {
        let conflict = ManagedFailure::State(ManagedStateError::OperationConflict);
        let Some(stored) = self.load_machine(&request.instance_id)? else {
            return Ok(Some(Err(ManagedFailure::State(
                ManagedStateError::RecoveryRequired,
            ))));
        };
        Ok(Some(Err(match &stored.machine.phase {
            DurablePhase::Active { active }
                if active.launch_receipt.operation_id() == &request.operation_id
                    && active.launch_receipt.request_fingerprint()
                        == &intent.request_fingerprint =>
            {
                return Ok(Some(Ok(LaunchAdmission::Replay(Box::new(
                    active.launch_receipt.clone(),
                )))));
            }
            DurablePhase::Active { .. } if !restores => {
                ManagedFailure::State(ManagedStateError::MachineAlreadyExists)
            }
            DurablePhase::Launching {
                intent: existing, ..
            } if existing.as_ref() == intent => {
                ManagedFailure::State(ManagedStateError::RecoveryRequired)
            }
            // The launch that still holds the turn has recorded its failure and not answered yet.
            // A resume waits instead: over its own failure it is launched again.
            DurablePhase::Terminal {
                basis,
                operation: OperationKind::Launch,
                operation_id,
                request_fingerprint,
                receipt,
            } if request.resume.is_none()
                && matches!(
                    basis.as_ref(),
                    TerminalBasis::Launch { intent: existing, .. } if existing.as_ref() == intent
                )
                && operation_id == &request.operation_id
                && request_fingerprint == &intent.request_fingerprint =>
            {
                ManagedFailure::ReplayUnavailable(ReplayEvidence::from_receipt(
                    receipt.as_ref().clone(),
                ))
            }
            DurablePhase::Terminal { .. } | DurablePhase::Recovery { .. } => return Ok(None),
            _ => conflict,
        })))
    }
}
