//! The fingerprints a launch is recorded and matched under.

use crate::{Backend, RequestFingerprint, StateStore, WorkloadIdentity, fingerprint};

use super::{Engine, LaunchMachineRequest, LockedLaunch, ManagedFailure, ManagedStateError};

pub(super) struct LaunchFingerprints {
    /// The launch before the checkpoint, fork source or volume it is made from joins it.
    pub(super) unbound: RequestFingerprint,
    /// The launch before the option to be kept alive joins it. What a stopped machine was
    /// allocated as does not say whether it was kept alive, so its start is matched against this.
    pub(super) allocation: RequestFingerprint,
    /// The whole request, which the record and the receipt carry.
    pub(super) request: RequestFingerprint,
}

impl<B: Backend, S: StateStore> Engine<B, S> {
    pub(super) fn launch_fingerprints(
        &mut self,
        request: &LaunchMachineRequest,
        workload: &WorkloadIdentity,
        locked: Option<&LockedLaunch<'_>>,
    ) -> Result<LaunchFingerprints, ManagedFailure> {
        let launch = fingerprint::launch(
            workload,
            &request.instance_id,
            request.machine_name.as_ref(),
            &request.shape,
            request.windowed,
            request.cpu_tier.is_eco(),
        );
        // Joined only when there is one, so every launch that resumes nothing keeps the
        // fingerprint it was recorded under before a Suspension joined it.
        let unbound = match &request.resume {
            Some(resume) => fingerprint::resume(&launch, &resume.suspension_id),
            None => launch,
        };
        let allocation = match locked {
            Some(LockedLaunch::Checkpoint {
                checkpoint,
                fork_source: Some(source),
                ..
            }) => {
                self.validate_fork_source(source, request, workload)?;
                fingerprint::fork(&unbound, checkpoint, source)
            }
            Some(LockedLaunch::Checkpoint {
                checkpoint,
                fork_source: None,
                ..
            }) => fingerprint::restore(&unbound, checkpoint),
            Some(LockedLaunch::Workspace(_)) => {
                let volume = request
                    .volume
                    .as_ref()
                    .ok_or(ManagedFailure::State(ManagedStateError::OperationConflict))?;
                fingerprint::workspace(&unbound, &volume.id)
            }
            None => unbound.clone(),
        };
        let request = if request.keep_alive {
            fingerprint::kept_alive(&allocation)
        } else {
            allocation.clone()
        };
        Ok(LaunchFingerprints {
            unbound,
            allocation,
            request,
        })
    }
}
