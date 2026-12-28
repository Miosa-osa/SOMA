use std::{
    sync::Arc,
    time::{Duration, Instant, SystemTime},
};

use crate::runner::journal::RefusalKind;
use soma::{ExecutionReceipt, LaunchMachineRequest, MachineName};

use crate::{
    facade::CommandOutcome,
    runner::{
        backend::{Backend, Busy, CallTiming},
        clock::iso8601_micros,
        idle::Lifetime,
        ids::SandboxId,
        journal::{Entry, EntryKind, LaunchPreparation, Size},
        keys::Principal,
        public_wire::{self, PlatformError},
        sandboxes::{LaunchFailure, Owner},
        starting::{LaunchState, Starting},
    },
    wire::operation_id,
};

use super::routing::scope::EXEC_SCOPE;
use crate::runner::{principal::Misplaced, sandboxes::Reservation};

use super::{
    Runner, RunnerResponse, TENANT_LABEL_PREFIX, Timing, command, detached, entry, failure_code,
    length::{Length, unread_answers},
    millis,
    params::{CreateParams, EgressRequest},
    strays::{self, abandoned_launch},
    timing::LaunchPhases,
    with_journal,
};

mod body;
mod early;
mod failure;
mod wait;

// Its own and its sibling module's, so `early` reads them from `super::*` as it did when they
// were written here.
use body::{CreateOutcome, created_entry};

/// One create, prepared to the point where all that is left is its launch.
///
/// The two doors a create can take from here differ only in when they answer; everything before
/// the launch, and everything the answer is made of, is the same for both, so it is gathered once
/// rather than passed as six arguments each.
struct PreparedCreate {
    /// What the launch is made on. It holds the create's place until the launch has ended,
    /// whichever door answered and whether or not the request is still there.
    backend: Backend,
    /// The sandbox the runner minted for this create.
    id: SandboxId,
    /// The launch that brings its machine up.
    launch: LaunchMachineRequest,
    /// What the request asked for, which the answer is made from.
    params: CreateParams,
    /// The project the create was for, for the journal.
    project: Option<String>,
}

impl Runner {
    pub(super) async fn create(
        &self,
        principal: &Principal,
        body: &[u8],
        timing: &mut Timing,
    ) -> RunnerResponse {
        let journal = |status: u16, sandbox: Option<&SandboxId>, project: Option<String>| {
            Some(entry(
                EntryKind::Create,
                principal,
                project,
                sandbox,
                status,
            ))
        };
        // Every segment is additive to the header, so the runner's own work is
        // timed here rather than inferred from the client's view of the request.
        let prep_started = Instant::now();
        let (params, scope_id) = match self.create_params(principal, body) {
            Ok(placed) => placed,
            Err(response) => {
                let status = response.status;
                return with_journal(*response, journal(status, None, None));
            }
        };
        let project = params.project_id.clone();
        let Some(mut backend) = self.starting() else {
            return with_journal(
                RunnerResponse::runtime_busy(),
                journal(429, None, project).map(|mut entry| {
                    entry.refusal = Some(RefusalKind::RuntimeBusy);
                    entry
                }),
            );
        };
        let id = SandboxId::mint(self.config.host_tag);
        // Its command holds a facade for as long as any other does, so it is counted as one.
        if params.run.is_some()
            && let Some(instance) = id.instance_id()
        {
            match Self::running_on(&backend, principal, &instance) {
                Ok(counted) => backend = counted,
                Err(refusal) => {
                    let status = refusal.status;
                    return with_journal(*refusal, journal(status, None, project));
                }
            }
        }
        // The tenant's share on this runner is one atomic counter (contract C3).
        if !principal.tenant.admit() {
            return with_journal(
                RunnerResponse::refusal(429, "rate_limited"),
                journal(429, None, project).map(|mut entry| {
                    entry.refusal = Some(RefusalKind::TenantShare);
                    entry
                }),
            );
        }
        let owner = Owner {
            tenant_id: principal.key.tenant_id.clone(),
            key_id: Some(principal.key.key_id.clone()),
            project_id: project.clone(),
            scope_id,
            created: Instant::now(),
            slot: principal.tenant.counter(),
        };
        let lifetime = Lifetime::for_create(
            params.timeout_seconds,
            params.idle_timeout_seconds,
            principal.tenant.policy.max_lifetime_seconds,
        );
        self.sandboxes.reserve(id.clone(), &owner, lifetime);
        let image = params.image.clone().unwrap_or_else(|| self.image.clone());
        self.sandboxes.launched_from(&id, image);
        // What the create named is remembered from here, so a window can be opened the moment the
        // sandbox is up and the answer can say what the sandbox was given.
        if let Some(egress) = params.egress {
            self.windows.created(&id, egress.word(), params.windowed);
        }
        // The tenant slot belongs to the sandbox once there is one, and to the launch until then,
        // which is given this. A request that ends before its launch began gives the slot back.
        let mut reservation = Reservation::new(std::sync::Arc::clone(&self.sandboxes), id.clone());
        let Some(launch) = self.launch_request(&id, &principal.key.tenant_id, &params) else {
            self.sandboxes.abandon(&id);
            return with_journal(
                RunnerResponse::create_unavailable(),
                journal(503, Some(&id), project),
            );
        };
        timing.prep = prep_started.elapsed();
        let prepared = PreparedCreate {
            backend,
            id,
            launch,
            params,
            project,
        };
        if prepared.params.wait_ready {
            self.create_and_wait(principal, &prepared, timing, reservation)
                .await
        } else {
            // The answer hands the record to the launch, which owns its lifecycle from here.
            self.create_before_ready(principal, &prepared, timing, &mut reservation)
                .await
        }
    }

    fn launch_request(
        &self,
        id: &SandboxId,
        tenant_id: &str,
        params: &CreateParams,
    ) -> Option<LaunchMachineRequest> {
        let instance_id = id.instance_id()?;
        let operation = operation_id(None).ok()?;
        let image = params.image.clone().unwrap_or_else(|| self.image.clone());
        let cpu_tier = params
            .cpu_tier
            .unwrap_or_else(|| self.config.launch.cpu_tier());
        let mut request =
            LaunchMachineRequest::new(operation, instance_id, image, params.shape.clone())
                .with_ephemeral_writeback(self.config.launch.ephemeral_writeback)
                .with_huge_pages(self.config.launch.huge_pages)
                .with_cpu_tier(cpu_tier)
                // The runner ends a sandbox by the lifetime it promised. A host left to end an
                // idle machine by itself would end one that was promised longer.
                .with_keep_alive(true);
        if params.windowed {
            request = request.with_windowed_egress();
        }
        Some(
            match MachineName::parse(format!("{TENANT_LABEL_PREFIX}{tenant_id}")) {
                Ok(name) => request.with_name(name),
                Err(_) => request,
            },
        )
    }
}
