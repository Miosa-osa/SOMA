//! `GET /api/v1/sandboxes/{id}/tunnel/{port}`: a raw byte stream to a guest port (C9).
//!
//! The same key, tenant and rate rules as `exec` apply, because the route is dispatched after
//! them. Everything here happens before the `101`, so every refusal reaches the caller as an
//! ordinary status: an unknown or foreign sandbox is `404`, one owned by another runner is
//! `421` (an upgraded connection is never forwarded), a port outside the policy is `403`, a
//! full sandbox or host is `429`, a sandbox created without a network is `422`, and a guest that
//! does not answer is `502`.
//!
//! On success the response carries a [`TunnelHandoff`]: the guest connection, the place the
//! tunnel holds in the table, and the idle timeout. The transport sends the `101`, takes the
//! upgraded connection, and pumps bytes until both sides have ended or one is gone, the tunnel
//! idles out, or its key may no longer open it.
//!
//! A `101` admits a connection and not one request, so the key is asked about again every second
//! for as long as the tunnel is open. The question is the one its request answered: is the key in
//! the table, may its tenant use the runner, and does it still reach this sandbox with the scope a
//! tunnel needs. A feed that is late or disconnected changes none of that, so it ends no tunnel.

use std::{sync::Arc, time::Duration};

use tokio::io::{AsyncRead, AsyncWrite};

use crate::{
    admission::TurnUse,
    runner::{
        ids::SandboxId,
        keys::{KeyTable, Principal},
        public_wire::PlatformError,
        sandboxes::Reach,
    },
    tunnel::{Refusal, TunnelSlot, UPGRADE_TOKEN},
};

use super::{Runner, RunnerRequest, RunnerResponse, Timing, forward, routing::scope::EXEC_SCOPE};

/// A guest connection waiting for the transport to finish the upgrade.
pub struct TunnelHandoff {
    pub guest: crate::tunnel::AsyncGuest,
    /// Held until the tunnel ends, so the table counts it for exactly as long as it lives.
    pub slot: TunnelSlot,
    pub idle: Duration,
    /// Reports traffic as sandbox activity.
    pub touch: Box<dyn Fn() + Send + Sync>,
    /// Whether the key it was opened with could still open it.
    pub allowed: Box<dyn Fn() -> bool + Send + Sync>,
}

impl TunnelHandoff {
    /// Moves bytes between `client` and the guest until the tunnel ends, and gives its place back.
    pub async fn run(self, client: impl AsyncRead + AsyncWrite + Unpin) {
        let _slot = self.slot;
        crate::tunnel::pump(client, self.guest, self.idle, &*self.touch, &*self.allowed).await;
    }
}

impl std::fmt::Debug for TunnelHandoff {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("TunnelHandoff")
            .field("idle", &self.idle)
            .finish_non_exhaustive()
    }
}

impl Runner {
    pub(super) async fn tunnel(
        &self,
        principal: &Principal,
        raw_id: &str,
        raw_port: &str,
        request: &RunnerRequest,
        timing: &mut Timing,
    ) -> RunnerResponse {
        let id = match self.addressed(raw_id) {
            Ok(id) => id,
            Err(response) => return *response,
        };
        let Some(port) = raw_port.parse::<u16>().ok().filter(|port| *port != 0) else {
            return RunnerResponse::platform(&PlatformError::new(
                400,
                "INVALID_PORT",
                "the tunnel port must be 1 to 65535",
                false,
            ));
        };
        if !request.upgrade {
            return RunnerResponse::platform(&PlatformError::new(
                426,
                "UPGRADE_REQUIRED",
                "a tunnel needs HTTP/1.1 with `Connection: Upgrade` and `Upgrade: soma-tunnel`",
                false,
            ))
            .header("upgrade", UPGRADE_TOKEN.to_owned())
            .header("connection", "Upgrade".to_owned());
        }
        // A guest with no machine behind it has nothing listening, so a sandbox whose create
        // answered before it was up is waited for here rather than dialled into.
        let waited = match self.wait_for_launch(&id, principal).await {
            Ok(waited) => waited,
            Err(response) => return *response,
        };
        timing.wait = waited;
        // Held while the guest is dialled; the tunnel itself keeps its sandbox alive by
        // reporting traffic, so the sandbox's own lifetime still ends it.
        let held = match self.sandboxes.hold(&id, principal) {
            Ok(held) => held,
            Err(refused) => return forward::unavailable(&refused),
        };
        let Some(instance_id) = id.instance_id() else {
            return RunnerResponse::platform(&PlatformError::sandbox_not_found());
        };
        // The dial asks the machine's host, behind whatever command it is running, so it takes
        // one of the sandbox's places for as long as it holds a facade. The tunnel holds neither.
        let backend = match self.admitted_holding(principal, held, &instance_id, TurnUse::Work) {
            Ok(backend) => backend,
            Err(refused) => return *refused,
        };
        let slot = match self
            .tunnels
            .admit(Some(&principal.key.tenant_id), &id.to_string(), port)
        {
            Ok(slot) => slot,
            Err(refused) => return refusal(Refusal::from(refused)),
        };
        let dialled = {
            let instance_id = instance_id.clone();
            backend
                .call(move |facade| facade.tunnel(&instance_id, port))
                .await
        };
        drop(backend);
        match dialled {
            Ok((Ok(stream), call)) => {
                timing.call = call;
                let Ok(guest) = crate::tunnel::into_async(stream) else {
                    return refusal(crate::facade::TunnelFailure::Unavailable.into());
                };
                let (sandboxes, touched) = (Arc::clone(&self.sandboxes), id.clone());
                let mut response = RunnerResponse::new(101, Vec::new());
                response.tunnel = Some(TunnelHandoff {
                    guest,
                    slot,
                    idle: self.tunnels.policy().idle,
                    touch: Box::new(move || sandboxes.touch(&touched)),
                    allowed: Box::new(self.still_allowed(request.authorization.as_deref(), id)),
                });
                response
            }
            Ok((Err(failure), call)) => {
                timing.call = call;
                refusal(failure.into())
            }
            Err(_busy) => RunnerResponse::runtime_busy(),
        }
    }

    /// Whether the key behind `authorization` could open a tunnel to `id` at the time of asking.
    fn still_allowed(
        &self,
        authorization: Option<&str>,
        id: SandboxId,
    ) -> impl Fn() -> bool + Send + Sync + use<> {
        // The token itself is not kept for as long as the tunnel may live.
        let hash = KeyTable::hash_of(authorization);
        let require_stated = self.config.require_key_scopes;
        let (keys, sandboxes) = (Arc::clone(&self.keys), Arc::clone(&self.sandboxes));
        move || {
            hash.and_then(|hash| keys.admit_hash(&hash).ok())
                .is_some_and(|principal| {
                    principal.key.scopes.permits(EXEC_SCOPE, require_stated)
                        && matches!(sandboxes.reach(&id, &principal), Reach::Within(_))
                })
        }
    }
}

fn refusal(refusal: Refusal) -> RunnerResponse {
    RunnerResponse::platform(&PlatformError::new(
        refusal.status,
        refusal.public_code,
        refusal.message,
        refusal.retryable,
    ))
}
