//! A resume sent again under its own operation: it is answered with the sandbox the first one
//! started (ADR 0118).

use serde::Serialize;
use soma::{ExecutionReceipt, InstanceId, OperationId};
use soma_local::{EarlierResume, SuspensionFailure};

use super::refusal;
use crate::{
    envelope::ApiError, facade::SandboxFacade, failure::stated_since, handler::support::success,
    http::response::Response, tenant::TenantId, version::ApiVersion,
};

/// The version from which such a repeat is answered; an earlier one reads "not found" still.
const REPEATED_RESUME_SINCE: ApiVersion = ApiVersion::new(1, 19);

#[derive(Serialize)]
struct ResumedReport {
    instance_id: InstanceId,
    state: &'static str,
    resumed_from: String,
}

pub(super) fn resumed(instance_id: InstanceId, from: &str, receipt: &ExecutionReceipt) -> Response {
    success(
        201,
        "suspension.resume",
        &ResumedReport {
            instance_id,
            state: "ready",
            resumed_from: from.to_owned(),
        },
        Some(receipt),
    )
}

/// The resume a request may be a repeat of.
pub(super) struct Repeat<'a> {
    pub(super) suspension_id: &'a str,
    /// The operation the caller stated. One the service drew names no earlier request.
    pub(super) operation: Option<&'a OperationId>,
    pub(super) instance_id: Option<&'a InstanceId>,
    pub(super) tenant: &'a TenantId,
}

impl Repeat<'_> {
    /// The earlier resume, unless it was another tenant's or named another sandbox. Neither is
    /// told apart from there having been none.
    pub(super) fn earlier<F: SandboxFacade + ?Sized>(
        &self,
        facade: &mut F,
    ) -> Result<Option<EarlierResume>, ApiError> {
        let Some(operation) = self
            .operation
            .filter(|_| stated_since(REPEATED_RESUME_SINCE))
        else {
            return Ok(None);
        };
        let earlier = facade
            .earlier_resume(self.suspension_id, operation)
            .map_err(|failure| refusal(&failure))?;
        Ok(earlier.filter(|earlier| {
            (self.tenant.is_platform() || earlier.tenant == self.tenant.as_str())
                && self
                    .instance_id
                    .is_none_or(|named| named == &earlier.instance_id)
        }))
    }

    /// Answers `failure`, unless the Suspension is gone because this very resume spent it and its
    /// sandbox still runs.
    pub(super) fn answer<F: SandboxFacade + ?Sized>(
        &self,
        facade: &mut F,
        failure: &SuspensionFailure,
    ) -> Result<Response, ApiError> {
        if matches!(failure, SuspensionFailure::Unknown)
            && let Some(earlier) = self.earlier(facade)?
            && let Some(receipt) = &earlier.receipt
        {
            return Ok(resumed(earlier.instance_id, self.suspension_id, receipt));
        }
        Err(refusal(failure))
    }
}
