//! The facade call that launches a fork, and the journal line of the sandbox it makes.

use std::{sync::Arc, time::Instant};

use soma::{InstanceId, LaunchMachineRequest, MachineName, MachineShape, OciImage, OperationId};

use crate::{
    envelope::failure_body,
    facade::SandboxFacade,
    failure::managed_error,
    handler::checkpoint,
    http::response::Response,
    runner::{
        config::LaunchConfig,
        ids::SandboxId,
        journal::{Entry, Journal, Size},
        principal::PlanLimits,
        sandboxes::{Reservation, Sandboxes},
    },
};

use super::super::{millis, restore::destroyed_meanwhile, strays::unrecorded_failure};

/// A fork whose destination is reserved, as the facade call that launches it takes it along.
pub(super) struct Forking {
    pub(super) registry: Arc<Sandboxes>,
    pub(super) launch: LaunchConfig,
    pub(super) paperwork: Journal,
    pub(super) asked: Instant,
    /// The destination's line, still without its size.
    pub(super) created: Entry,
    /// None for a destination this runner already holds, whose fork was sent again.
    pub(super) reservation: Option<Reservation>,
    pub(super) source: InstanceId,
    pub(super) checkpoint_id: OperationId,
    pub(super) destination: SandboxId,
    /// The shape the caller stated.
    pub(super) shape: Option<MachineShape>,
    pub(super) plan: PlanLimits,
}

impl Forking {
    pub(super) fn run(
        self,
        facade: &mut dyn SandboxFacade,
        operation: OperationId,
        instance: InstanceId,
        image: OciImage,
        owner: MachineName,
    ) -> Response {
        let shape = match source_shape(facade, &self.source, self.shape) {
            Ok(shape) => shape.unwrap_or_else(|| self.launch.shape.clone()),
            Err(refused) => return refused,
        };
        // A fork sent again names a sandbox that is already there.
        if self.reservation.is_some()
            && let Err(refused) = self.plan.admit(&shape)
        {
            return Response::new(refused.status, refused.body());
        }
        let size = Size::of(&shape);
        let launch = LaunchMachineRequest::new(operation, instance, image.clone(), shape)
            .with_ephemeral_writeback(self.launch.ephemeral_writeback)
            .with_huge_pages(self.launch.huge_pages)
            .with_cpu_tier(self.launch.cpu_tier())
            // As a create does: the runner's clock is the one that ends it.
            .with_keep_alive(true)
            .with_name(owner);
        let response = checkpoint::fork_as(
            facade,
            launch,
            &self.source,
            &self.checkpoint_id,
            self.destination.as_str(),
            unrecorded_failure(
                &self.registry,
                &self.destination,
                self.reservation.is_some(),
            ),
        );
        if response.status == 200 {
            if let Some(reservation) = self.reservation {
                // A fork makes a sandbox as a create does, so it is on the journal as one, also
                // when its client has gone.
                if reservation.confirm() {
                    self.paperwork.record(Entry {
                        ms: millis(self.asked.elapsed()),
                        size: Some(size),
                        ..self.created
                    });
                }
            } else if !self.registry.stands(&self.destination) {
                return destroyed_meanwhile(facade, &self.registry, &self.destination);
            }
            self.registry.launched_from(&self.destination, image);
        }
        response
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
