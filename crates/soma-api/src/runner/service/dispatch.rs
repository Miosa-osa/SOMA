//! Which handler serves a request, and what a key is refused before one does.

use std::time::Instant;

use crate::runner::keys::Principal;

use super::{
    Runner, RunnerRequest, RunnerResponse, Timing, intake,
    routing::{Route, route},
};

impl Runner {
    pub(super) async fn dispatch(
        &self,
        request: &RunnerRequest,
        timing: &mut Timing,
    ) -> RunnerResponse {
        let route = route(&request.method, &request.path);
        match route {
            Route::Health => return self.health(),
            Route::NotFound => return RunnerResponse::refusal(404, "not_found"),
            _ => {}
        }
        let started = Instant::now();
        let principal = match self.keys.admit(request.authorization.as_deref()) {
            Ok(principal) => principal,
            Err(refusal) => return intake::unadmitted(refusal),
        };
        let answered = self
            .answered(&principal, route, request, timing, started)
            .await;
        self.counted(&principal, route, answered)
    }

    /// The answer to a request whose key is admitted. Each return is one [`Self::counted`] counts.
    async fn answered(
        &self,
        principal: &Principal,
        route: Route<'_>,
        request: &RunnerRequest,
        timing: &mut Timing,
        started: Instant,
    ) -> RunnerResponse {
        let limit = principal
            .key
            .rate_per_second
            .unwrap_or(self.config.rate_per_second);
        if !self.limiter.allow(&principal.key.key_id, limit, started) {
            return RunnerResponse::refusal(429, "rate_limited").header("retry-after", "1".into());
        }
        if let Err(refused) = self.route_scoped(principal, route) {
            return *refused;
        }
        if let Err(refused) = self.has_read(principal, route) {
            return *refused;
        }
        timing.auth = started.elapsed();
        if let Some(forwarded) = self.forward_to_owner(principal, route, request).await {
            return forwarded;
        }
        if self.awaits_recovery(route) {
            return RunnerResponse::runtime_busy();
        }
        match route {
            Route::Create => self.create(principal, &request.body, timing).await,
            Route::Get(id) => self.get_sandbox(principal, id, timing).await,
            Route::Pause(id) => self.pause(principal, id, &request.body, timing).await,
            Route::Resume(id) => self.resume(principal, id, &request.body, timing).await,
            Route::Checkpoint(id) => self.checkpoint(principal, id, &request.body, timing).await,
            Route::ListCheckpoints => self.list_checkpoints(principal, timing).await,
            Route::DeleteCheckpoint(checkpoint_id) => {
                self.delete_checkpoint(principal, checkpoint_id, None, &request.body, timing)
                    .await
            }
            Route::DeleteSandboxCheckpoint(id, checkpoint_id) => {
                self.delete_checkpoint(principal, checkpoint_id, Some(id), &request.body, timing)
                    .await
            }
            Route::Exec(id) => self.exec(principal, id, &request.body, timing).await,
            Route::ExecStream(id) => {
                self.exec_stream(principal, id, &request.body, request.received, timing)
                    .await
            }
            Route::Destroy(id) => self.destroy(principal, id, timing).await,
            Route::Restore(id) => self.restore(principal, id, &request.body, timing).await,
            Route::Fork(id) => self.fork(principal, id, &request.body, timing).await,
            Route::Tunnel(id, port) => self.tunnel(principal, id, port, request, timing).await,
            Route::Extend(id) => self.extend(principal, id, &request.body, timing).await,
            Route::List => self.list(principal, timing).await,
            Route::Files(id, call) => self.files(principal, id, call, request, timing).await,
            Route::EgressOpen(id) => self.open_egress(principal, id, &request.body, timing).await,
            Route::EgressClose(id, window) => {
                self.close_egress(principal, id, window, timing).await
            }
            Route::Network(id) => self.network(principal, id, timing).await,
            Route::Forward(forward) => {
                self.forward(principal, forward, &request.body, timing)
                    .await
            }
            Route::Health | Route::NotFound => RunnerResponse::refusal(404, "not_found"),
        }
    }
}
