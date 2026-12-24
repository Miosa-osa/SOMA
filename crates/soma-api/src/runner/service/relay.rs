//! Answering a call about another host's sandbox through its owner (contract C2).

use crate::runner::{
    ids::SandboxId,
    keys::Principal,
    peers::{Forwarded, Peers},
    public_wire::PlatformError,
    unread::OWN_STREAM_BYTES,
};

use super::{Runner, RunnerRequest, RunnerResponse, routing::Route};

impl Runner {
    /// Lets this runner forward calls about other hosts' sandboxes to their owners.
    pub fn set_peers(&mut self, peers: Peers) {
        self.peers = Some(peers);
    }

    /// Passes a call about another host's sandbox to its owner, adding `Soma-Runner-Url`.
    ///
    /// `None` means this runner answers itself: the id is ours or malformed, the request was
    /// already forwarded once, or the owner is unknown or unreachable (then `421`).
    ///
    /// A request that was handed to the owner's link and never answered is `421` only when its
    /// method is idempotent, so that sending it again does nothing the first did not. Any other
    /// is answered `502 FORWARD_OUTCOME_UNKNOWN`, which is not retryable: a command names no
    /// operation of its own, so one sent again after the owner had started it would run twice.
    pub(super) async fn forward_to_owner(
        &self,
        principal: &Principal,
        route: Route<'_>,
        request: &RunnerRequest,
    ) -> Option<RunnerResponse> {
        // An upgraded connection cannot be handed on: a tunnel to another runner's sandbox is
        // answered `421`, and the caller reconnects to the runner the answer names.
        if matches!(route, Route::Tunnel(..)) {
            return None;
        }
        // Nor can a body that is still arriving: an upload to another runner's sandbox is
        // answered `421` the same way, and the client sends it to the owner.
        if request.streamed.is_some() {
            return None;
        }
        let tag = SandboxId::parse(route.sandbox_id()?)?.tag();
        if tag == self.config.host_tag || request.forwarded {
            return None;
        }
        let runner_url = self.runner_url(tag);
        let unread = self.owing(&principal.key.tenant_id, route.length());
        let unread = unread.stream(OWN_STREAM_BYTES);
        let response = match self.peers.as_ref()?.forward(tag, request, unread).await {
            Forwarded::Answered(response) => *response,
            Forwarded::NotSent => return None,
            Forwarded::Unanswered if request.method.is_idempotent() => return None,
            Forwarded::Unanswered => RunnerResponse::platform(
                &PlatformError::new(
                    502,
                    "FORWARD_OUTCOME_UNKNOWN",
                    "the runner that holds this sandbox was sent the request and did not answer; \
                     it may have acted on it, so read the sandbox's state before sending it again",
                    false,
                )
                .with_details(serde_json::json!({"runner_url": runner_url})),
            ),
        };
        Some(response.header("soma-runner-url", runner_url))
    }
}
