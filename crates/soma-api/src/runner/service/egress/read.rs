//! Reading a sandbox's network record, and finding the sandbox an egress request names.

use std::time::{Instant, SystemTime};

use serde_json::{Value, json};

use crate::runner::{
    clock::iso8601_micros,
    ids::SandboxId,
    keys::Principal,
    public_wire::PlatformError,
    sandboxes::{Held, Unavailable},
};

use super::{Runner, RunnerResponse, Timing, outcome, wire::json_body};

impl Runner {
    /// `GET /api/v1/sandboxes/{id}/network`
    ///
    /// What the runner records: the network the create named and the window it opened. It is the
    /// runner's record, not a reading of the kernel; the close and the sweep are what enforce it.
    /// It asks nothing of the host, and so takes no facade.
    pub(in crate::runner::service) async fn network(
        &self,
        principal: &Principal,
        raw_id: &str,
        timing: &mut Timing,
    ) -> RunnerResponse {
        let (id, _instance, _held) = match self.egress_target(principal, raw_id, timing).await {
            Ok(target) => target,
            Err(response) => return *response,
        };
        let windowed = self.windows.is_windowed(&id);
        let base = self.windows.base(&id);
        let window = self.windows.current(&id);
        let open = window.as_ref().filter(|window| !window.opening);
        let current = match (base, open) {
            (None, _) => Value::Null,
            (Some(_), Some(window)) => json!({"egress": "internet", "dns": window.dns}),
            (Some(base), None) => json!({"egress": base, "dns": base == "internet"}),
        };
        let expires_at = open.map(|window| {
            iso8601_micros(
                SystemTime::now() + window.expires.saturating_duration_since(Instant::now()),
            )
        });
        RunnerResponse::new(
            200,
            json_body(&json!({
                "sandbox_id": id.as_str(),
                "base": base.map(|egress| json!({"egress": egress, "windowed": windowed})),
                "current": current,
                "window_id": open.map(|window| window.id.as_str()),
                "expires_at": expires_at,
            })),
        )
    }

    /// The sandbox a request names, once it is the caller's, up, and held for the call.
    pub(super) async fn egress_target<'a>(
        &'a self,
        principal: &Principal,
        raw_id: &str,
        timing: &mut Timing,
    ) -> Result<(SandboxId, soma::InstanceId, Held<'a>), Box<RunnerResponse>> {
        let id = self.addressed(raw_id)?;
        timing.wait = self.wait_for_launch(&id, principal).await?;
        let held = match self.sandboxes.hold(&id, principal) {
            Ok(held) => held,
            Err(Unavailable::Busy) => {
                return Err(Box::new(RunnerResponse::platform(
                    &PlatformError::exec_busy(),
                )));
            }
            Err(Unavailable::NotFound | Unavailable::Overdue | Unavailable::Destroyed(..)) => {
                return Err(Box::new(RunnerResponse::platform(
                    &PlatformError::sandbox_not_found(),
                )));
            }
            Err(Unavailable::LaunchFailed(failure)) => {
                return Err(Box::new(outcome::launch_failed(failure)));
            }
        };
        let instance = id.instance_id().ok_or_else(|| {
            Box::new(RunnerResponse::platform(&PlatformError::sandbox_not_found()))
        })?;
        Ok((id, instance, held))
    }
}
