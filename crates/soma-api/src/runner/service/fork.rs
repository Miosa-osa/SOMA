use std::sync::Arc;

use soma::{InstanceId, LaunchMachineRequest, MachineName, MachineShape, OciImage, OperationId};

use crate::{
    envelope::failure_body,
    facade::SandboxFacade,
    failure::managed_error,
    handler::checkpoint,
    http::response::Response,
    runner::{
        idle::Lifetime,
        ids::SandboxId,
        keys::Principal,
        principal::Placement,
        public_wire::PlatformError,
        sandboxes::{Held, Reach, Reservation, Unavailable},
    },
    wire::operation_id,
};

use super::{
    Runner, RunnerResponse, TENANT_LABEL_PREFIX, Timing, forward, restore::destroyed_meanwhile,
};

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ForkBody {
    operation_id: Option<OperationId>,
    checkpoint_id: OperationId,
    image: Option<String>,
    shape: Option<MachineShape>,
}

/// The fork's operation and whether the caller stated it, its checkpoint, the image to launch and
/// the shape, if one was stated.
type Parsed = (
    OperationId,
    bool,
    OperationId,
    OciImage,
    Option<MachineShape>,
);

enum ForkDestination {
    Existing(Held),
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
        if self.feed_is_stale() {
            return RunnerResponse::feed_stale();
        }
        let Some(backend) = self.starting() else {
            return RunnerResponse::runtime_busy();
        };
        let tenant = &principal.key.tenant_id;
        // The tenant label checked below knows nothing of projects. A source this runner records
        // outside the key's scope is not there for this key, whatever its label says.
        let reach = self.sandboxes.reach(&id, principal);
        if reach == Reach::Outside {
            return not_found();
        }
        let Ok(owner) = MachineName::parse(format!("{TENANT_LABEL_PREFIX}{tenant}")) else {
            return not_found();
        };
        let probe = source.clone();
        match backend
            .call(move |facade| facade.restore_owner(&probe))
            .await
        {
            Ok((Ok(Some(label)), _)) if label == owner => {}
            Ok((Ok(_), _)) => return not_found(),
            Ok((Err(_), _)) | Err(_) => return RunnerResponse::runtime_busy(),
        }
        let (op_id, named, checkpoint_id, image, stated) =
            match self.parse_fork_body(tenant, &id, body) {
                Ok(parsed) => parsed,
                Err(response) => return *response,
            };
        // A fork holds its source's state, so it lives in its source's project.
        let Ok(placed) =
            self.durable_project(principal, reach, &source, Some(checkpoint_id.as_str()))
        else {
            return not_found();
        };
        let destination = id.fork(tenant, &op_id);
        let Some(instance) = destination.instance_id() else {
            return RunnerResponse::runtime_busy();
        };
        // Either is the launch's from here and not this request's, which may be dropped under it.
        let (backend, reservation) = match self.reserve_fork(principal, &destination, named, placed)
        {
            Ok(ForkDestination::Existing(held)) => (backend.holding(held), None),
            Ok(ForkDestination::New(reservation)) => (backend, Some(reservation)),
            Err(response) => return *response,
        };
        let registry = Arc::clone(&self.sandboxes);
        let config = Arc::clone(&self.config);
        let destination_id = destination.as_str().to_owned();
        let result = backend
            .call(move |facade| {
                let shape = match source_shape(facade, &source, stated) {
                    Ok(shape) => shape.unwrap_or_else(|| config.launch.shape.clone()),
                    Err(refused) => return refused,
                };
                let launch = LaunchMachineRequest::new(op_id, instance, image.clone(), shape)
                    .with_ephemeral_writeback(config.launch.ephemeral_writeback)
                    .with_huge_pages(config.launch.huge_pages)
                    .with_cpu_tier(config.launch.cpu_tier())
                    // As a create does: the runner's clock is the one that ends it.
                    .with_keep_alive(true)
                    .with_name(owner);
                let response = checkpoint::fork_as(
                    facade,
                    launch,
                    &source,
                    &checkpoint_id,
                    destination.as_str(),
                );
                if response.status == 200 {
                    if let Some(reservation) = reservation {
                        reservation.confirm();
                    } else if !registry.stands(&destination) {
                        return destroyed_meanwhile(facade, &registry, &destination);
                    }
                    registry.launched_from(&destination, image);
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
        tenant: &str,
        source: &SandboxId,
        body: &[u8],
    ) -> Result<Parsed, Box<RunnerResponse>> {
        let Ok(body) = serde_json::from_slice::<ForkBody>(body) else {
            return Err(Box::new(RunnerResponse::platform(
                &PlatformError::invalid_param(
                    "body",
                    "expected checkpoint_id and optional operation_id, image, and shape",
                ),
            )));
        };
        let retained = self.checkpoints.get(
            tenant,
            source.instance_id().as_ref(),
            body.checkpoint_id.as_str(),
        );
        let named = body.operation_id.is_some();
        let op_id = match body.operation_id {
            Some(op) => op,
            None => operation_id(None).map_err(|_| Box::new(RunnerResponse::runtime_busy()))?,
        };
        let image = match body.image {
            Some(raw) => {
                OciImage::parse(self.config.launch.relaunch_image(&raw)).map_err(|_| {
                    Box::new(RunnerResponse::platform(&PlatformError::invalid_param(
                        "image",
                        "expected a valid OCI image reference",
                    )))
                })?
            }
            None => retained
                .and_then(|entry| entry.image)
                .or_else(|| self.sandboxes.image_of(source))
                .unwrap_or_else(|| self.image.clone()),
        };
        Ok((op_id, named, body.checkpoint_id, image, body.shape))
    }

    fn reserve_fork(
        &self,
        principal: &Principal,
        destination: &SandboxId,
        named: bool,
        placed: Placement,
    ) -> Result<ForkDestination, Box<RunnerResponse>> {
        match self.sandboxes.hold(destination, principal) {
            Ok(held) => return Ok(ForkDestination::Existing(held)),
            // A fork sent again after a restart names the sandbox its first attempt left. One whose
            // caller stated no operation is always the first.
            Err(Unavailable::NotFound) if named && self.sandboxes.awaits_recovery(destination) => {
                return Err(Box::new(RunnerResponse::runtime_busy()));
            }
            Err(Unavailable::NotFound) => {}
            Err(error) => return Err(Box::new(forward::unavailable(&error))),
        }
        if !principal.tenant.admit() {
            return Err(Box::new(RunnerResponse::refusal(429, "rate_limited")));
        }
        let owner = super::restore::readmitted(principal, placed);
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

/// The shape to fork with: the one stated, or else the one `source` was launched with.
///
/// A fork is admitted only for the shape its source was launched with, and the source's durable
/// record is the one place that has it for every sandbox: any size, before and after a restart.
/// `None` is a source whose record holds none.
fn source_shape(
    facade: &mut dyn SandboxFacade,
    source: &InstanceId,
    stated: Option<MachineShape>,
) -> Result<Option<MachineShape>, Response> {
    if stated.is_some() {
        return Ok(stated);
    }
    facade.recorded_shape(source).map_err(|failure| {
        let error = managed_error(&failure);
        Response::new(error.status(), failure_body("sandbox.fork", error))
    })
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

#[cfg(test)]
#[path = "fork_tests.rs"]
mod tests;
