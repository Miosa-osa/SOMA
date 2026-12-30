//! Same-Instance checkpoint restore through the authenticated runner.

use std::{sync::Arc, time::Instant};

use soma::{InstanceId, MachineName, MachineState, OciImage};

use crate::{
    Response,
    facade::SandboxFacade,
    handler::checkpoint,
    runner::{
        idle::Lifetime,
        ids::SandboxId,
        journal::EntryKind,
        keys::Principal,
        principal::Placement,
        public_wire::PlatformError,
        sandboxes::{Owner, Reach, Reservation, Sandboxes, Unavailable},
    },
};

use super::{
    Runner, RunnerResponse, TENANT_LABEL_PREFIX, Timing,
    checkpoint::RetainedCheckpoint,
    forward,
    pause::is_in,
    strays::{abandoned_launch, unrecorded_failure},
    transitions::watched,
};

impl Runner {
    pub(super) async fn restore(
        &self,
        principal: &Principal,
        raw_id: &str,
        body: &[u8],
        timing: &mut Timing,
    ) -> RunnerResponse {
        let id = match self.addressed(raw_id) {
            Ok(id) => id,
            Err(response) => return *response,
        };
        let Some(instance) = id.instance_id() else {
            return not_found();
        };
        let label = format!("{TENANT_LABEL_PREFIX}{}", principal.key.tenant_id);
        let Ok(label) = MachineName::parse(label) else {
            return not_found();
        };
        if self.feed_is_stale() {
            return RunnerResponse::feed_stale();
        }
        let Some(backend) = self.starting() else {
            return RunnerResponse::runtime_busy();
        };
        timing.wait = match self.wait_for_launch(&id, principal).await {
            Ok(waited) => waited,
            Err(response) => return *response,
        };
        let mut reservation = None;
        // The hold, like the reservation below, is the restore's and not this request's, which
        // may be dropped while the restore runs.
        let backend = match self.sandboxes.hold(&id, principal) {
            Ok(held) => backend.holding(held),
            Err(Unavailable::NotFound) => {
                // Not held is two things: a sandbox this runner lost its record of, which the
                // tenant label below may still vouch for, and one it records outside this key's
                // scope, which is not there for this key and must not read as one that is.
                let reach = self.sandboxes.reach(&id, principal);
                let checkpoint = named(body, "checkpoint_id");
                let Ok(placed) =
                    self.durable_project(principal, reach, &instance, checkpoint.as_deref())
                else {
                    return not_found();
                };
                let probe = instance.clone();
                match backend
                    .call(move |facade| facade.restore_owner(&probe))
                    .await
                {
                    Ok((Ok(Some(owner)), _)) if owner == label => {}
                    Ok((Ok(_), _)) => return not_found(),
                    Ok((Err(_), _)) | Err(_) => return RunnerResponse::runtime_busy(),
                }
                if !principal.tenant.admit() {
                    return RunnerResponse::refusal(429, "rate_limited");
                }
                let owner = readmitted(principal, placed);
                let lifetime = self.readmitted_lifetime(principal);
                if !self
                    .sandboxes
                    .reserve_restore(id.clone(), owner.clone(), lifetime)
                {
                    owner.give_back_slot();
                    return forward::unavailable(&Unavailable::Busy);
                }
                reservation = Some(Reservation::new(Arc::clone(&self.sandboxes), id.clone()));
                backend
            }
            Err(error) => return forward::unavailable(&error),
        };
        let registry = Arc::clone(&self.sandboxes);
        let image = named(body, "image")
            .map(|stated| self.config.launch.relaunch_image(&stated).to_owned());
        let (body, target) = (body.to_vec(), instance.clone());
        let note = self.note(EntryKind::Resume, principal, &id);
        let result = backend
            .call(move |facade| {
                let restore = move |facade: &mut dyn SandboxFacade| {
                    let response = checkpoint::restore_as(
                        facade,
                        instance,
                        &body,
                        label,
                        |stated| image.clone().unwrap_or(stated),
                        unrecorded_failure(&registry, &id, reservation.is_some()),
                    );
                    if response.status == 200 {
                        if let Some(reserved) = reservation {
                            reserved.confirm();
                        } else if !registry.stands(&id) {
                            return destroyed_meanwhile(facade, &registry, &id);
                        }
                        if let Some(image) = image.and_then(|image| OciImage::parse(image).ok()) {
                            registry.launched_from(&id, image);
                        }
                    }
                    response
                };
                watched(note, facade, restore, |facade, answer| {
                    runs(facade, &target, answer)
                })
            })
            .await;
        match result {
            Ok((response, call)) => {
                timing.call = call;
                RunnerResponse::new(response.status, response.body)
            }
            Err(_) => RunnerResponse::runtime_busy(),
        }
    }
}

/// Whether the sandbox runs after a restore that was answered so. One sent again is answered with
/// what the first did, and a sandbox that was paused since then stays paused.
fn runs(facade: &mut dyn SandboxFacade, instance: &InstanceId, answer: &Response) -> bool {
    answer.status == 200 && !is_in(facade, instance, MachineState::Paused)
}

impl Runner {
    /// The lifetime of a sandbox that a restore or a fork records for `principal`: the one a
    /// create that names no timeout gets, the tenant's default as a deadline, under its cap.
    pub(super) fn readmitted_lifetime(&self, principal: &Principal) -> Lifetime {
        let policy = &principal.tenant.policy;
        Lifetime::for_create(
            policy
                .default_timeout_seconds
                .unwrap_or(self.config.launch.default_timeout_seconds),
            None,
            policy.max_lifetime_seconds,
        )
    }

    /// Where a call is recorded (its project, and the scope entry it is confined to) when it reaches the durable state of `instance` without
    /// holding its record, as a fork from it or a restore of it does.
    ///
    /// The runner's own record says so when it has one. Without one, an indexed checkpoint of
    /// that sandbox remembers its project, and with neither the project is unknown: the tenant
    /// label then vouches for the sandbox to an unscoped key, and a scoped key is refused.
    ///
    /// # Errors
    ///
    /// Returns `Err` when the sandbox, or the checkpoint named, is outside the key's scope.
    pub(super) fn durable_project(
        &self,
        principal: &Principal,
        reach: Reach,
        instance: &soma::InstanceId,
        checkpoint_id: Option<&str>,
    ) -> Result<Placement, ()> {
        let tenant = &principal.key.tenant_id;
        let retained = checkpoint_id
            .and_then(|checkpoint| self.checkpoints.get(tenant, Some(instance), checkpoint));
        if retained
            .as_ref()
            .is_some_and(|entry| !entry.answers_to(&principal.key))
        {
            return Err(());
        }
        let remembered = retained
            .as_ref()
            .map(RetainedCheckpoint::placement)
            .unwrap_or_default();
        match reach {
            Reach::Within(recorded) if recorded.scope().is_some() => Ok(recorded),
            Reach::Within(_) => Ok(remembered),
            Reach::Unrecorded if retained.is_some() || principal.key.projects.reaches(None) => {
                Ok(remembered)
            }
            Reach::Outside | Reach::Unrecorded => Err(()),
        }
    }
}

/// Takes down the machine a restore, or a fork sent again, built for a sandbox whose destroy
/// finished while it waited for its turn, and answers that the sandbox is gone.
pub(super) fn destroyed_meanwhile(
    facade: &mut dyn crate::facade::SandboxFacade,
    sandboxes: &Sandboxes,
    id: &SandboxId,
) -> Response {
    abandoned_launch(facade, sandboxes, id);
    let gone = PlatformError::sandbox_not_found();
    Response::new(gone.status, gone.body())
}

/// The owner of a sandbox that a restore or a fork records for `principal`, whose tenant slot the
/// caller has already taken.
pub(super) fn readmitted(principal: &Principal, placed: Placement) -> Owner {
    Owner {
        tenant_id: principal.key.tenant_id.clone(),
        key_id: Some(principal.key.key_id.clone()),
        project_id: placed.project_id,
        scope_id: placed.scope_id,
        created: Instant::now(),
        slot: principal.tenant.counter(),
    }
}

/// The text a restore body gives `field`, if it can be read at all.
fn named(body: &[u8], field: &str) -> Option<String> {
    let body = crate::document::parse(body)?;
    Some(body.get(field)?.as_str()?.to_owned())
}

fn not_found() -> RunnerResponse {
    RunnerResponse::platform(&PlatformError::sandbox_not_found())
}
