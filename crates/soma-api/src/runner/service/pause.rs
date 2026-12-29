//! First-class runner routes for `GET /api/v1/sandboxes/{id}`, `POST .../pause`, and
//! `POST .../resume`, backed directly by KVM in-place pause/resume (`<1ms`).
//!
//! Each asks the machine's host, which answers one request at a time, so behind a running
//! command it waits as a file call does, holding a facade. Each therefore takes one of its
//! sandbox's places and one of its tenant's first (see `turn`).

use serde::Serialize;
use soma::{BackendKind, InspectMachineRequest, InstanceId, MachineState};
use soma_local::PauseFailure;

use crate::{
    admission::TurnUse,
    facade::SandboxFacade,
    runner::{
        journal::EntryKind,
        keys::Principal,
        public_wire::{self, PlatformError},
    },
    wire::operation_id,
};

use super::{Runner, RunnerResponse, Timing, forward::unavailable, outcome, transitions::watched};

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ResidentBody {}

#[derive(Serialize)]
struct ResidentResult<'a> {
    id: &'a str,
    instance_id: &'a InstanceId,
    state: &'static str,
}

#[derive(Serialize)]
struct ResidentResponse<'a> {
    id: &'a str,
    ok: bool,
    operation: &'static str,
    result: ResidentResult<'a>,
    state: &'static str,
}

#[derive(Serialize)]
struct InspectResult<'a> {
    backend: BackendKind,
    id: &'a str,
    instance_id: &'a InstanceId,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<&'static str>,
    state: &'static str,
}

#[derive(Serialize)]
struct InspectResponse<'a> {
    id: &'a str,
    ok: bool,
    operation: &'static str,
    result: InspectResult<'a>,
    state: &'static str,
}

impl Runner {
    /// `GET /api/v1/sandboxes/{id}`: inspects live sandbox state directly through the facade.
    pub(super) async fn get_sandbox(
        &self,
        principal: &Principal,
        raw_id: &str,
        timing: &mut Timing,
    ) -> RunnerResponse {
        let id = match self.addressed(raw_id) {
            Ok(id) => id,
            Err(response) => return *response,
        };
        let waited = match self.wait_for_launch(&id, principal).await {
            Ok(waited) => waited,
            Err(response) => return *response,
        };
        timing.wait = waited;
        let held = match self.sandboxes.hold(&id, principal) {
            Ok(held) => held,
            Err(refused) => return unavailable(&refused),
        };
        let Some(instance_id) = id.instance_id() else {
            return RunnerResponse::platform(&PlatformError::sandbox_not_found());
        };
        let Ok(op_id) = operation_id(None) else {
            return RunnerResponse::runtime_busy();
        };
        let backend = match self.admitted_holding(principal, held, &instance_id, TurnUse::Work) {
            Ok(backend) => backend,
            Err(refused) => return *refused,
        };
        let request = InspectMachineRequest::new(op_id, instance_id);
        match backend.call(move |facade| facade.inspect(request)).await {
            Ok((Ok(snapshot), call)) => {
                timing.call = call;
                let state = state_word(snapshot.state);
                let result_state = envelope_state_word(snapshot.state);
                self.sandboxes
                    .set_paused(&id, snapshot.state == MachineState::Paused);
                let body = public_wire::encode(&InspectResponse {
                    id: id.as_str(),
                    ok: true,
                    operation: "sandbox.get",
                    result: InspectResult {
                        backend: snapshot.backend,
                        id: id.as_str(),
                        instance_id: &snapshot.instance_id,
                        reason: snapshot.stopped_reason(),
                        state: result_state,
                    },
                    state,
                });
                RunnerResponse::new(200, body)
            }
            Ok((Err(failure), call)) => {
                timing.call = call;
                RunnerResponse::platform(&outcome::failure_error(&failure))
            }
            Err(_busy) => RunnerResponse::runtime_busy(),
        }
    }

    /// `POST /api/v1/sandboxes/{id}/pause`: pauses a running sandbox in-place via KVM.
    pub(super) async fn pause(
        &self,
        principal: &Principal,
        raw_id: &str,
        body: &[u8],
        timing: &mut Timing,
    ) -> RunnerResponse {
        self.resident_transition(principal, raw_id, body, true, timing)
            .await
    }

    /// `POST /api/v1/sandboxes/{id}/resume`: resumes a paused sandbox in-place via KVM.
    pub(super) async fn resume(
        &self,
        principal: &Principal,
        raw_id: &str,
        body: &[u8],
        timing: &mut Timing,
    ) -> RunnerResponse {
        self.resident_transition(principal, raw_id, body, false, timing)
            .await
    }

    async fn resident_transition(
        &self,
        principal: &Principal,
        raw_id: &str,
        body: &[u8],
        pausing: bool,
        timing: &mut Timing,
    ) -> RunnerResponse {
        let id = match self.addressed(raw_id) {
            Ok(id) => id,
            Err(response) => return *response,
        };
        let waited = match self.wait_for_launch(&id, principal).await {
            Ok(waited) => waited,
            Err(response) => return *response,
        };
        timing.wait = waited;
        let held = match self.sandboxes.hold(&id, principal) {
            Ok(held) => held,
            Err(refused) => return unavailable(&refused),
        };
        if !body.iter().all(u8::is_ascii_whitespace)
            && serde_json::from_slice::<ResidentBody>(body).is_err()
        {
            return RunnerResponse::platform(&PlatformError::invalid_param(
                "body",
                "expected an empty body or empty JSON object",
            ));
        }
        let Some(instance_id) = id.instance_id() else {
            return RunnerResponse::platform(&PlatformError::sandbox_not_found());
        };
        let backend = match self.admitted_holding(principal, held, &instance_id, TurnUse::Work) {
            Ok(backend) => backend,
            Err(refused) => return *refused,
        };
        let target = instance_id.clone();
        let (kind, reached) = if pausing {
            (EntryKind::Pause, MachineState::Paused)
        } else {
            (EntryKind::Resume, MachineState::Ready)
        };
        let note = self.note(kind, principal, &id);
        let outcome = backend
            .call(move |facade| {
                let transition = |facade: &mut dyn SandboxFacade| {
                    if pausing {
                        facade.pause(&target)
                    } else {
                        facade.resume(&target)
                    }
                };
                watched(note, facade, transition, |facade, outcome| match outcome {
                    Ok(()) => true,
                    Err(PauseFailure::NotFound) => false,
                    // Not confirmed is not the same as not done.
                    Err(PauseFailure::Unavailable) => is_in(facade, &target, reached),
                })
            })
            .await;
        let (operation, state, code, message) = if pausing {
            (
                "sandbox.pause",
                "paused",
                "pause_unavailable",
                "the sandbox host did not confirm pause",
            )
        } else {
            (
                "sandbox.resume",
                "running",
                "resume_unavailable",
                "the sandbox host did not confirm resume",
            )
        };
        match outcome {
            Ok((Ok(()), call)) => {
                timing.call = call;
                self.sandboxes.set_paused(&id, pausing);
                let payload = public_wire::encode(&ResidentResponse {
                    id: id.as_str(),
                    ok: true,
                    operation,
                    result: ResidentResult {
                        id: id.as_str(),
                        instance_id: &instance_id,
                        state,
                    },
                    state,
                });
                RunnerResponse::new(200, payload)
            }
            Ok((Err(PauseFailure::NotFound), call)) => {
                timing.call = call;
                RunnerResponse::platform(&PlatformError::sandbox_not_found())
            }
            Ok((Err(PauseFailure::Unavailable), call)) => {
                timing.call = call;
                RunnerResponse::platform(&PlatformError::new(503, code, message, true))
            }
            Err(_busy) => RunnerResponse::runtime_busy(),
        }
    }
}

pub(super) fn is_in(
    facade: &mut dyn SandboxFacade,
    instance: &InstanceId,
    state: MachineState,
) -> bool {
    let Ok(operation) = operation_id(None) else {
        return false;
    };
    let request = InspectMachineRequest::new(operation, instance.clone());
    facade
        .inspect(request)
        .is_ok_and(|snapshot| snapshot.state == state)
}

const fn state_word(state: MachineState) -> &'static str {
    match state {
        MachineState::Ready => "running",
        MachineState::Paused => "paused",
        MachineState::Stopping => "stopping",
        MachineState::Stopped => "stopped",
    }
}

/// C2b `soma.api.v1` envelope state word inside `result.state` for `sandbox.get`.
/// Existing runner SDKs (`@miosa/sdk` `SomaSandboxGetResult` and `@computesdk/miosa`
/// `waitForRunnerReady`) poll `result.state === "ready"`, matching `/v1/sandboxes/{id}`.
const fn envelope_state_word(state: MachineState) -> &'static str {
    match state {
        MachineState::Ready => "ready",
        MachineState::Paused => "paused",
        MachineState::Stopping => "stopping",
        MachineState::Stopped => "stopped",
    }
}
