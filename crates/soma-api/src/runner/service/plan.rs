//! What the tenant's plan lets one sandbox have, wherever a request names its size.

use serde_json::json;
use soma::MachineShape;
use soma_local::CheckpointLimits;

use crate::{
    http::request::Method,
    resources::ResourcesBody,
    runner::{principal::PlanLimits, public_wire::PlatformError},
};

use super::routing::Forward;

impl PlanLimits {
    /// Refuses a machine of `shape` when it is larger than the plan allows.
    pub(super) fn admit(&self, shape: &MachineShape) -> Result<(), PlatformError> {
        self.within(Some(shape.vcpu_count()), Some(shape.memory_mib()))
    }

    /// Refuses a forwarded resize to more than the plan allows.
    ///
    /// The body is read as the handler behind the route reads it, so one this cannot read is
    /// refused there and changes nothing.
    pub(super) fn admit_resize(
        &self,
        route: Forward<'_>,
        body: &[u8],
    ) -> Result<(), PlatformError> {
        if route.method != Method::Patch || route.suffix != "/resources" {
            return Ok(());
        }
        serde_json::from_slice::<ResourcesBody>(body).map_or(Ok(()), |asked| {
            self.within(asked.cpu_count, asked.memory_mb)
        })
    }

    /// The most checkpoints the tenant may have asked for on one host.
    pub(super) const fn checkpoints(&self) -> CheckpointLimits {
        CheckpointLimits {
            max_count: self.max_checkpoints,
            max_bytes: self.max_checkpoint_bytes,
        }
    }

    fn within(&self, cpu_count: Option<u16>, memory_mb: Option<u64>) -> Result<(), PlatformError> {
        for (field, asked, limit) in [
            ("cpu_count", cpu_count.map(u64::from), self.max_cpu_count),
            ("memory_mb", memory_mb, self.max_memory_mb),
        ] {
            if let (Some(asked), Some(limit)) = (asked, limit)
                && asked > limit
            {
                let message =
                    format!("your plan allows a sandbox at most {limit} `{field}`, not {asked}");
                return Err(exceeded(field, limit, &message));
            }
        }
        Ok(())
    }
}

/// The refusal of what would exceed the plan's `limit` for `field`.
pub(super) fn exceeded(field: &str, limit: u64, message: &str) -> PlatformError {
    PlatformError::new(403, "PLAN_LIMIT_EXCEEDED", message, false)
        .with_details(json!({"field": field, "limit": limit}))
}

#[cfg(test)]
#[path = "plan_tests.rs"]
mod tests;
