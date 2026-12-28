use std::{
    future::Future,
    sync::Arc,
    time::{Duration, Instant},
};

use soma::{DestroyMachineRequest, ManagedFailure, ManagedStateError, StateStoreFailureKind};

use crate::{
    admission::TurnUse,
    runner::{
        backend::{Backend, CallTiming},
        ids::SandboxId,
        journal::{Entry, EntryKind},
        keys::Principal,
        public_wire::{self, PlatformError},
        sandboxes::{Owner, Unavailable},
    },
    wire::operation_id,
};

use super::{
    Runner, RunnerResponse, Timing, detached, entry, failure_code, millis, outcome,
    refused_sandbox, with_journal,
};

impl Runner {
    pub(super) async fn destroy(
        &self,
        principal: &Principal,
        raw_id: &str,
        timing: &mut Timing,
    ) -> RunnerResponse {
        let id = match self.addressed(raw_id) {
            Ok(id) => id,
            Err(response) => return refused_sandbox(*response, EntryKind::Destroy, principal),
        };
        let journal = |status: u16, owner: Option<&Owner>, lifetime: Option<Duration>| {
            let mut entry = entry(
                EntryKind::Destroy,
                principal,
                owner.and_then(|owner| owner.project_id.clone()),
                Some(&id),
                status,
            );
            entry.lifetime_ms = lifetime.map(millis);
            Some(entry)
        };
        // A destroy of a sandbox whose create answered before it was up waits for the launch:
        // destroying a machine that is still being built is a race the launch would win, and a
        // launch that failed is answered as the create would have answered it.
        let waited = match self.wait_for_launch(&id, principal).await {
            Ok(waited) => waited,
            Err(response) => {
                let status = response.status;
                return with_journal(*response, journal(status, None, None));
            }
        };
        timing.wait = waited;
        let owner = match self.sandboxes.begin_destroy(&id, principal) {
            Ok(owner) => owner,
            Err(Unavailable::Destroyed(_, lifetime)) => {
                // A repeated destroy answers as the first one did, and is not paperwork again.
                return RunnerResponse::new(200, destroyed_body(&id, lifetime));
            }
            Err(Unavailable::NotFound | Unavailable::Overdue) => {
                let error = PlatformError::sandbox_not_found();
                return with_journal(RunnerResponse::platform(&error), journal(404, None, None));
            }
            Err(Unavailable::Busy | Unavailable::Ending) => {
                let error = PlatformError::destroy_busy();
                return with_journal(RunnerResponse::platform(&error), journal(409, None, None));
            }
            Err(Unavailable::LaunchFailed(failure)) => {
                let response = outcome::launch_failed(failure);
                let status = response.status;
                return with_journal(response, journal(status, None, None));
            }
        };
        // A destroy waits for its sandbox's turn on a pooled facade, so it takes one of its
        // tenant's places for endings first, as the loopback listener counts the same request.
        // Refused, the sandbox is given back as it was, for the destroy sent again. An id with
        // no instance is refused by the release itself, before any facade.
        let admitted = id
            .instance_id()
            .map(|instance| self.admitted(principal, &instance, TurnUse::Destroy));
        let backend = match admitted {
            Some(Ok(backend)) => backend,
            Some(Err(refused)) => {
                self.sandboxes.release(&id);
                let status = refused.status;
                return with_journal(*refused, journal(status, Some(&owner), None));
            }
            None => self.backend.clone(),
        };
        // The destroy runs to its end even if this request is dropped while it runs, so the
        // sandbox is never left claimed by a destroy nobody is waiting for (see [`detached`]).
        let began = Instant::now();
        let mut unread = entry(
            EntryKind::Destroy,
            principal,
            owner.project_id.clone(),
            Some(&id),
            0,
        );
        let (paperwork, created) = (self.journal.clone(), owner.created);
        let orphaned = move |release: Release| {
            let (status, lifetime) = release.outcome.journaled(created);
            unread.status = status;
            unread.lifetime_ms = lifetime.map(millis);
            unread.ms = millis(began.elapsed());
            paperwork.record(unread);
        };
        let Some(result) = detached::finish(self.release(&id, backend), orphaned).await else {
            self.sandboxes.release(&id);
            let error = PlatformError::destroy_outcome_unknown("destroy_lost");
            return with_journal(
                RunnerResponse::platform(&error),
                journal(503, Some(&owner), None),
            );
        };
        if let Some(call) = result.timing {
            timing.call = call;
        }
        let (status, lifetime) = result.outcome.journaled(owner.created);
        let response = match result.outcome {
            Released::Gone(_) => {
                RunnerResponse::new(200, destroyed_body(&id, lifetime.unwrap_or_default()))
            }
            Released::Failed(code) => {
                RunnerResponse::platform(&PlatformError::destroy_outcome_unknown(code))
            }
            Released::Busy => RunnerResponse::runtime_busy(),
            Released::Held => RunnerResponse::platform(&PlatformError::destroy_busy()),
        };
        with_journal(response, journal(status, Some(&owner), lifetime))
    }

    /// Destroys one sandbox the caller has already claimed with `begin_destroy` or the reaper.
    ///
    /// The future owns everything it needs, so it can outlive the request that asked for it.
    /// That includes `backend`, and with it the admission place a caller's destroy took: the
    /// place is given back when the facade this leases is back in the pool, not when the
    /// request ends.
    fn release(
        &self,
        id: &SandboxId,
        backend: Backend,
    ) -> impl Future<Output = Release> + Send + 'static {
        let (sandboxes, windows, id) = (
            Arc::clone(&self.sandboxes),
            Arc::clone(&self.windows),
            id.clone(),
        );
        async move {
            let failed = |code| Release {
                outcome: Released::Failed(code),
                timing: None,
            };
            let Some(instance_id) = id.instance_id() else {
                sandboxes.release(&id);
                return failed("invalid_instance_id");
            };
            let Ok(operation) = operation_id(None) else {
                sandboxes.release(&id);
                return failed("operation_id_rejected");
            };
            let request = DestroyMachineRequest::new(operation, instance_id);
            match backend.call(move |facade| facade.destroy(request)).await {
                // A sandbox the state store does not know is already gone, which is what was
                // asked.
                Ok((
                    Ok(_) | Err(ManagedFailure::State(ManagedStateError::MachineNotFound)),
                    call,
                )) => {
                    let at = Instant::now();
                    sandboxes.destroyed(&id, at);
                    windows.forget(&id);
                    Release {
                        outcome: Released::Gone(at),
                        timing: Some(call),
                    }
                }
                Ok((Err(failure), call)) => {
                    // Still recorded, and ready, so the destroy sent again and the reaper can
                    // each claim it. The engine is what refuses it commands in between.
                    sandboxes.release(&id);
                    let outcome = match failure {
                        ManagedFailure::StateStore(StateStoreFailureKind::Conflict) => {
                            Released::Held
                        }
                        other => Released::Failed(failure_code(&other)),
                    };
                    Release {
                        outcome,
                        timing: Some(call),
                    }
                }
                Err(_busy) => {
                    sandboxes.release(&id);
                    Release {
                        outcome: Released::Busy,
                        timing: None,
                    }
                }
            }
        }
    }

    /// One sweep of contract C7: destroys every sandbox whose lifetime has run out or whose
    /// tenant is suspended, and forgets old destroyed ones.
    ///
    /// Egress windows are not closed here. A destroy can wait for its sandbox's turn, and a
    /// window that has run out does not wait behind it: see [`Self::sweep_windows`].
    ///
    /// The fast lane's sandboxes expired on the control plane's schedule; a runner sandbox has
    /// no one else to end it, so the runner does, and journals it as `expire`.
    /// The control plane's own reaper stays as a backstop.
    pub async fn reap(&self) {
        let now = Instant::now();
        self.sandboxes.sweep(now);
        self.end_strays().await;
        // A sandbox whose record is gone takes its network record with it.
        self.forget_gone_windows();
        let keys = &self.keys;
        self.sandboxes
            .cap_unrecorded(|tenant| keys.max_lifetime(tenant));
        let claimed = self
            .sandboxes
            .claim_expired(now, |tenant| keys.reap_reason(tenant));
        for (id, owner, reason) in claimed {
            // The runner's own work, one sandbox at a time: it takes no tenant's place.
            let result = self.release(&id, self.backend.clone()).await;
            if let Released::Gone(at) = result.outcome {
                self.journal.record(Entry {
                    kind: EntryKind::Expire,
                    tenant_id: owner.tenant_id.clone(),
                    key_id: owner.key_id.clone(),
                    project_id: owner.project_id.clone(),
                    sandbox_id: Some(id.to_string()),
                    status: 200,
                    ms: result
                        .timing
                        .map_or(0, |call| millis(call.pool + call.exec)),
                    exit_code: None,
                    cpu_ms: None,
                    lifetime_ms: Some(millis(at.saturating_duration_since(owner.created))),
                    reason: Some(reason),
                    launch: None,
                    refusal: None,
                });
            }
        }
    }
}

struct Release {
    outcome: Released,
    timing: Option<CallTiming>,
}

enum Released {
    /// Destroyed at this instant.
    Gone(Instant),
    Failed(&'static str),
    Busy,
    /// Another operation still held the sandbox when the destroy gave up waiting for it
    /// ([`crate::local::TERMINATION_TURN_WAIT`]). What the engine has recorded by then is its
    /// own to say (`Engine::bound_termination_wait`); a destroy sent again finishes it.
    Held,
}

impl Released {
    /// The status the journal records for this outcome, and the sandbox's lifetime when it
    /// ended, given when it was created.
    fn journaled(&self, created: Instant) -> (u16, Option<Duration>) {
        match self {
            Self::Gone(at) => (200, Some(at.saturating_duration_since(created))),
            Self::Failed(_) => (503, None),
            Self::Busy => (429, None),
            Self::Held => (409, None),
        }
    }
}

fn destroyed_body(id: &SandboxId, lifetime: Duration) -> Vec<u8> {
    public_wire::encode(&public_wire::Destroyed {
        // `cpu_ms` and `mem_peak_bytes` stay null because the facade and the receipt it returns
        // carry no per-sandbox CPU or peak-memory figure today (contract C7). `lifetime_ms` is
        // the sandbox's uptime, so it is not repeated under a second name.
        cpu_ms: None,
        id: id.as_str(),
        lifetime_ms: millis(lifetime),
        mem_peak_bytes: None,
        operation_id: None,
        state: "destroyed",
        total_runtime_sec: None,
    })
}
