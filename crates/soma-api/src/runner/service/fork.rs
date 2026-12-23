use std::{sync::Arc, time::Instant};

use soma::{LaunchMachineRequest, MachineName, MachineShape, OciImage, OperationId};

use crate::{
    handler::checkpoint,
    runner::{
        idle::Lifetime,
        ids::SandboxId,
        keys::Principal,
        public_wire::PlatformError,
        sandboxes::{Held, Owner, Reach, Reservation, Unavailable},
    },
    wire::operation_id,
};

use super::{Runner, RunnerResponse, TENANT_LABEL_PREFIX, Timing, forward};

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ForkBody {
    operation_id: Option<OperationId>,
    checkpoint_id: OperationId,
    image: Option<String>,
    shape: Option<MachineShape>,
}

enum ForkDestination<'a> {
    Existing(Held<'a>),
    New(Reservation),
}

impl Runner {
    pub(super) async fn fork(
        &self,
        principal: &Principal,
        raw_source: &str,
        body: &[u8],
        timing: &mut Timing,
    ) -> RunnerResponse {
        let id = match self.addressed(raw_source) {
            Ok(id) => id,
            Err(response) => return *response,
        };
        let Some(source) = id.instance_id() else {
            return not_found();
        };
        if !self.keys.has_received()
            || self.keys.resync_required()
            || self.keys.feed_age(Instant::now()) > self.config.feed_stale_after()
        {
            return RunnerResponse::feed_stale();
        }
        let Ok(_permit) = self.admission.try_acquire() else {
            return RunnerResponse::runtime_busy();
        };
        let tenant = &principal.key.tenant_id;
        // The tenant label checked below knows nothing of projects. A source this runner records
        // outside the key's scope is not there for this key, whatever its label says.
        let recorded = match self.sandboxes.reach(&id, principal) {
            Reach::Outside => return not_found(),
            Reach::Within(project) => project,
            Reach::Unrecorded => None,
        };
        let Ok(owner) = MachineName::parse(format!("{TENANT_LABEL_PREFIX}{tenant}")) else {
            return not_found();
        };
        let probe = source.clone();
        match self
            .backend
            .call(move |facade| facade.restore_owner(&probe))
            .await
        {
            Ok((Ok(Some(label)), _)) if label == owner => {}
            Ok((Ok(_), _)) => return not_found(),
            Ok((Err(_), _)) | Err(_) => return RunnerResponse::runtime_busy(),
        }
        let (op_id, checkpoint_id, image, shape) = match self.parse_fork_body(body) {
            Ok(parsed) => parsed,
            Err(response) => return *response,
        };
        // The checkpoint remembers its sandbox's project after the sandbox's record is gone.
        let retained = self
            .checkpoints
            .get(checkpoint_id.as_str())
            .filter(|entry| entry.instance_id == source);
        if retained
            .as_ref()
            .is_some_and(|entry| !entry.answers_to(&principal.key))
        {
            return not_found();
        }
        // A fork holds its source's state, so it lives in its source's project.
        let project = recorded.or_else(|| retained.and_then(|entry| entry.project_id));
        let destination = id.fork(tenant, &op_id);
        let Some(instance) = destination.instance_id() else {
            return RunnerResponse::runtime_busy();
        };
        let (_held, reservation) = match self.reserve_fork(principal, &destination, project) {
            Ok(ForkDestination::Existing(held)) => (Some(held), None),
            Ok(ForkDestination::New(reservation)) => (None, Some(reservation)),
            Err(response) => return *response,
        };
        let registry = Arc::clone(&self.sandboxes);
        let launch = LaunchMachineRequest::new(op_id, instance, image, shape)
            .with_ephemeral_writeback(self.config.launch.ephemeral_writeback)
            .with_huge_pages(self.config.launch.huge_pages)
            .with_dedicated_cpu(self.config.launch.dedicated_cpu())
            .with_name(owner);
        let destination_id = destination.as_str().to_owned();
        let result = self
            .backend
            .call(move |facade| {
                let response = checkpoint::fork_as(
                    facade,
                    launch,
                    &source,
                    &checkpoint_id,
                    destination.as_str(),
                );
                if response.status == 200
                    && let Some(mut reservation) = reservation
                {
                    registry.confirm(&destination);
                    reservation.disarm();
                }
                response
            })
            .await;
        match result {
            Ok((response, call)) => {
                timing.call = call;
                let response_body = if response.status == 200 {
                    enrich_fork_body(&response.body, &destination_id)
                } else {
                    response.body
                };
                RunnerResponse::new(response.status, response_body)
            }
            Err(_) => RunnerResponse::runtime_busy(),
        }
    }

    fn parse_fork_body(
        &self,
        body: &[u8],
    ) -> Result<(OperationId, OperationId, OciImage, MachineShape), Box<RunnerResponse>> {
        let Ok(body) = serde_json::from_slice::<ForkBody>(body) else {
            return Err(Box::new(RunnerResponse::platform(
                &PlatformError::invalid_param(
                    "body",
                    "expected checkpoint_id and optional operation_id, image, and shape",
                ),
            )));
        };
        let retained = self.checkpoints.get(body.checkpoint_id.as_str());
        let op_id = match body.operation_id {
            Some(op) => op,
            None => operation_id(None).map_err(|_| Box::new(RunnerResponse::runtime_busy()))?,
        };
        let image = match body.image {
            Some(raw) => OciImage::parse(raw).map_err(|_| {
                Box::new(RunnerResponse::platform(&PlatformError::invalid_param(
                    "image",
                    "expected a valid OCI image reference",
                )))
            })?,
            None => retained
                .as_ref()
                .map_or_else(|| self.image.clone(), |entry| entry.image.clone()),
        };
        let shape = body.shape.unwrap_or_else(|| {
            retained.as_ref().map_or_else(
                || self.config.launch.shape.clone(),
                |entry| entry.shape.clone(),
            )
        });
        Ok((op_id, body.checkpoint_id, image, shape))
    }

    fn reserve_fork(
        &self,
        principal: &Principal,
        destination: &SandboxId,
        project_id: Option<String>,
    ) -> Result<ForkDestination<'_>, Box<RunnerResponse>> {
        let tenant = &principal.key.tenant_id;
        match self.sandboxes.hold(destination, principal) {
            Ok(held) => return Ok(ForkDestination::Existing(held)),
            Err(Unavailable::NotFound) => {}
            Err(error) => return Err(Box::new(forward::unavailable(&error))),
        }
        if !principal.tenant.admit() {
            return Err(Box::new(RunnerResponse::refusal(429, "rate_limited")));
        }
        let owner = Owner {
            tenant_id: tenant.clone(),
            key_id: Some(principal.key.key_id.clone()),
            project_id,
            created: Instant::now(),
            slot: principal.tenant.counter(),
        };
        let lifetime = Lifetime::for_create(
            principal
                .tenant
                .policy
                .default_timeout_seconds
                .unwrap_or(self.config.launch.default_timeout_seconds),
            None,
            principal.tenant.policy.max_lifetime_seconds,
        );
        if !self
            .sandboxes
            .reserve_restore(destination.clone(), owner.clone(), lifetime)
        {
            owner.give_back_slot();
            return Err(Box::new(forward::unavailable(&Unavailable::Busy)));
        }
        Ok(ForkDestination::New(Reservation::new(
            Arc::clone(&self.sandboxes),
            destination.clone(),
        )))
    }
}

fn enrich_fork_body(body: &[u8], destination_id: &str) -> Vec<u8> {
    let Ok(mut value) = serde_json::from_slice::<serde_json::Value>(body) else {
        return body.to_vec();
    };
    if let Some(map) = value.as_object_mut() {
        map.entry("id")
            .or_insert_with(|| serde_json::Value::String(destination_id.to_owned()));
        map.entry("state")
            .or_insert_with(|| serde_json::Value::String("running".to_owned()));
    }
    serde_json::to_vec(&value).unwrap_or_else(|_| body.to_vec())
}

fn not_found() -> RunnerResponse {
    RunnerResponse::platform(&PlatformError::sandbox_not_found())
}
