//! The platform's file routes on a sandbox this runner holds.
//!
//! A file call is addressed, waited for, and held exactly as a forwarded inspect or terminal
//! call is, so it reaches a sandbox only when every other per-sandbox route would. Its arguments
//! are then checked as the platform checks them, and the whole call runs on one facade lease: a
//! write that is several guest operations is one unit of work to the runner, which is what keeps
//! its temporary sibling from outliving it.
//!
//! A file call waits for its sandbox's turn while it holds a facade, so it takes one of the
//! sandbox's places and one of its tenant's first (see `turn`), and is refused without a facade
//! when either has none left.

use std::{sync::Arc, time::Instant};

use soma::{BackendFailureKind, InstanceId, ManagedFailure};
use tokio::time::timeout;

use crate::{
    admission::TurnUse,
    filesystem::FILE_TURN_WAIT,
    runner::{
        backend::Backend,
        files::{self, Answer, FileCall, FileError, OnFacade, Params, ParamsRefused, Plan, Stop},
        ids::SandboxId,
        keys::Principal,
        public_wire::PlatformError,
        unread::Room,
    },
};

use super::{
    BodyRoom, Runner, RunnerRequest, RunnerResponse, Timing,
    forward::unavailable,
    length::{Length, unread_answers},
    outcome,
    routing::Route,
};

/// The largest body read on the worker that serves its request.
const PLANNED_IN_PLACE_BYTES: usize = 64 * 1024;

impl Runner {
    pub(super) async fn files(
        &self,
        principal: &Principal,
        raw_id: &str,
        call: FileCall,
        request: &RunnerRequest,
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
        // Held until the last guest call has ended, also when the client went away first, so a
        // sandbox is never reaped for being idle under a write in progress.
        let held = match self.sandboxes.hold(&id, principal) {
            Ok(held) => held,
            Err(refused) => return unavailable(&refused),
        };
        let Some(instance_id) = id.instance_id() else {
            return RunnerResponse::platform(&PlatformError::sandbox_not_found());
        };
        if let Err(refused) = self.has_read(principal, Route::Files(raw_id, call)) {
            return *refused;
        }
        let backend = match self.admitted_holding(principal, held, &instance_id, TurnUse::Work) {
            Ok(backend) => backend,
            Err(refused) => return *refused,
        };
        // Kept to the end of this future, which ends early when the client goes away. A download
        // is read on after it.
        let request_is_here = Arc::new(());
        let backend = if call == FileCall::Download {
            backend
        } else {
            backend.asked_by(&request_is_here)
        };
        let held = Hold {
            id,
            tenant_id: principal.key.tenant_id.clone(),
            instance_id,
            backend,
            uploads: self.uploads.room(Some(principal.key.tenant_id.clone())),
        };
        match call {
            FileCall::Download => self.download(held, request, timing).await,
            FileCall::Upload => self.upload(held, request, timing).await,
            FileCall::RawUpload => self.raw_upload(held, request, timing).await,
            _ => {
                let appends = self.sandboxes.appends(&held.id);
                // Only what a guest holds is read into its room; any other answer is short.
                let length = Route::Files(raw_id, call).length();
                let room =
                    (length == Length::Open).then(|| self.owing(&held.tenant_id, length).owe(0));
                planned(call, held, request, (appends, room), timing).await
            }
        }
    }
}

/// A call whose whole body is in hand, performed on one facade lease.
///
/// An append waits for the sandbox's other appends before it takes one: each writes where the file
/// ended when it began, or publishes a file it found missing, so of two at once one would be lost.
/// Its turn is held by the call and not by the request, which may go away first. The wait for them
/// is part of how long the call waits for its sandbox.
async fn planned(
    call: FileCall,
    mut held: Hold,
    request: &RunnerRequest,
    (appends, mut room): (Arc<tokio::sync::Mutex<()>>, Option<Room>),
    timing: &mut Timing,
) -> RunnerResponse {
    // Reading and decoding a whole file is too long to keep a worker's other requests waiting.
    let plan = if request.body.len() > PLANNED_IN_PLACE_BYTES || request.content_encoding.is_some()
    {
        let request = request.clone();
        // It keeps the call's places to its end, also when the client goes away first.
        let planned = tokio::task::spawn_blocking(move || (plan(call, &request), held));
        match planned.await {
            Ok((plan, back)) => {
                held = back;
                plan
            }
            Err(_ended) => return RunnerResponse::runtime_busy(),
        }
    } else {
        plan(call, request)
    };
    let plan = match plan {
        Ok(plan) => plan,
        Err(error) => return refused(&error),
    };
    let asked = Instant::now();
    let turn = if plan.appends() {
        let Ok(turn) = timeout(FILE_TURN_WAIT, appends.lock_owned()).await else {
            let busy = ManagedFailure::Backend(BackendFailureKind::MachineBusy);
            return stopped(call, Stop::Failed(busy));
        };
        Some(turn)
    } else {
        None
    };
    let patience = FILE_TURN_WAIT.saturating_sub(asked.elapsed());
    let instance_id = held.instance_id;
    let caller = held.backend.caller().cloned();
    let performed = held
        .backend
        .call(move |facade| {
            let _turn = turn;
            let answer = plan.run(&mut OnFacade {
                facade,
                instance_id: &instance_id,
                caller,
                patience: Some(patience),
                room: room.as_mut(),
            });
            (answer, room)
        })
        .await;
    match performed {
        Ok(((outcome, room), call_timing)) => {
            timing.call = call_timing;
            let mut answer = answer(call, outcome);
            answer.room = room;
            answer
        }
        Err(_busy) => RunnerResponse::runtime_busy(),
    }
}

/// The call's checked arguments, from its query string and body.
fn plan(call: FileCall, request: &RunnerRequest) -> Result<Plan, FileError> {
    let compressed = if call == FileCall::Write {
        files::compression::is_zstd_request(request.content_encoding.as_deref())?
    } else {
        false
    };
    let decoded;
    let body: &[u8] = if compressed {
        decoded = files::compression::decompress_bounded(
            &request.body,
            files::MAX_JSON_WRITE_BODY_BYTES,
        )?;
        &decoded
    } else {
        &request.body
    };
    let params = Params::read(request.query.as_deref(), body).map_err(|refused| match refused {
        ParamsRefused::Query => FileError::invalid_query(),
        ParamsRefused::Body => FileError::invalid_body("the body is not one JSON object"),
    })?;
    Plan::of(call, &params)
}

/// The sandbox a held file call reaches, and the backend it reaches it on.
pub(super) struct Hold {
    pub(super) id: SandboxId,
    pub(super) tenant_id: String,
    pub(super) instance_id: InstanceId,
    /// Every guest operation of the call is made on this, so each holds the call's places.
    pub(super) backend: Backend,
    /// Empty room in its tenant's share of what uploads may hold.
    pub(super) uploads: BodyRoom,
}

fn answer(call: FileCall, outcome: Result<Answer, Stop>) -> RunnerResponse {
    match outcome {
        Ok(Answer { status, body }) => RunnerResponse::new(status, body),
        Err(stop) => stopped(call, stop),
    }
}

/// The answer for a call that stopped before it finished.
pub(super) fn stopped(call: FileCall, stop: Stop) -> RunnerResponse {
    match stop {
        Stop::Refused(refusal) => refused(&files::refusal(call, refusal)),
        // The sandbox itself could not be reached: the same answer every per-sandbox route gives.
        Stop::Failed(failure) => RunnerResponse::platform(&outcome::failure_error(&failure)),
        Stop::PartlyAppended => refused(&FileError::partly_appended()),
        Stop::NoRoom => RunnerResponse::platform(&unread_answers()),
        Stop::Replaced => refused(&FileError::replaced()),
        Stop::Unexpected => {
            eprintln!(
                "soma-api: runner file call {} got an answer it never gets",
                call.name()
            );
            RunnerResponse::platform(&PlatformError::agent_unavailable())
        }
    }
}

pub(super) fn refused(error: &FileError) -> RunnerResponse {
    RunnerResponse::new(error.status, error.body())
}
