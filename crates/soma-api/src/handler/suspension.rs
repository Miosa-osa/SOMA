//! The suspension routes (ADR 0034): suspend a running sandbox into a sealed Suspension, resume
//! one as a new sandbox, and discard one.

use serde::{Deserialize, Serialize};
use soma::{InstanceId, ManagedFailure, OciImage, OperationId, StateStoreFailureKind};
use soma_local::{ResumeRequest, SuspendRequest, SuspensionFailure};

use super::{
    scope,
    support::{optional_body, success},
};
use crate::capability::MissingCapability;
use crate::envelope::ApiError;
use crate::facade::SandboxFacade;
use crate::failure::{managed_error, stated_since};
use crate::http::response::Response;
use crate::owners::Resource;
use crate::tenant::{TenantId, identify};
use crate::version::ApiVersion;
use crate::wire::operation_id;

pub(crate) mod at_work;
mod repeat;
mod sizing;

use at_work::Suspending;
use repeat::{Repeat, resumed};
use sizing::Lowered;

/// How long a Suspension is kept when the caller does not say: seven days.
const DEFAULT_RETENTION_SECS: u64 = 7 * 24 * 60 * 60;
/// The version from which a suspension says whether the sandbox had lost writes.
const WRITES_LOST_SINCE: ApiVersion = ApiVersion::new(1, 19);

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SuspendBody {
    #[serde(default)]
    operation_id: Option<OperationId>,
    /// The image the sandbox was created from, kept so a resume need not name it.
    #[serde(default)]
    image: Option<String>,
    #[serde(default)]
    retention_secs: Option<u64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ResumeBody {
    #[serde(default)]
    operation_id: Option<OperationId>,
    /// The new sandbox's identity; one is generated when absent.
    #[serde(default)]
    instance_id: Option<InstanceId>,
    #[serde(default)]
    image: Option<String>,
    /// Asks the host not to end the resumed machine for idleness (ADR 0102).
    #[serde(default)]
    keep_alive: bool,
}

#[derive(Serialize)]
struct SuspendedReport {
    instance_id: InstanceId,
    state: &'static str,
    suspension_id: String,
    expires_unix: u64,
    sealed_bytes: u64,
    /// Told from [`WRITES_LOST_SINCE`] on, whether or not any were.
    #[serde(skip_serializing_if = "Option::is_none")]
    writes_lost: Option<bool>,
}

#[derive(Serialize)]
struct DiscardedReport {
    suspension_id: String,
    state: &'static str,
}

fn image(reference: Option<String>) -> Result<Option<OciImage>, ApiError> {
    reference
        .map(OciImage::parse)
        .transpose()
        .map_err(|_| ApiError::invalid("the image reference is not a valid OCI reference"))
}

pub(super) fn suspend<F: SandboxFacade + ?Sized>(
    facade: &mut F,
    instance_id: &InstanceId,
    tenant: &TenantId,
    body: &[u8],
) -> Result<Response, ApiError> {
    let body = optional_body::<SuspendBody>(body)?;
    // A suspension belongs to the sandbox's owner, also when the platform takes it.
    let owner = match facade.owners() {
        Some(owners) => owners
            .owner(Resource::Sandbox, instance_id.as_str())
            .map_err(|_| scope::unavailable())?,
        None => None,
    };
    let operation_id = operation_id(body.operation_id)?;
    // Before the host is asked anything: it would answer a second only once the first is done.
    let suspending = Suspending::begin(instance_id).ok_or_else(|| {
        super::destroy::ending_error(&ManagedFailure::StateStore(StateStoreFailureKind::Conflict))
    })?;
    let request = SuspendRequest {
        operation_id,
        instance_id: instance_id.clone(),
        tenant: owner.unwrap_or_else(|| tenant.as_str().to_owned()),
        image: image(body.image)?,
        retention_secs: body.retention_secs.unwrap_or(DEFAULT_RETENTION_SECS),
    };
    let lowered = Lowered::before(facade, instance_id);
    let network = crate::egress::windows().creation(instance_id);
    let suspended = facade.suspend(&request);
    // The sandbox has ended, so its range and the network it was created with go with it, as a
    // destroyed one's do. The host lets go of the identity before it seals, so a sandbox created
    // meanwhile may have recorded a network of its own, which stays.
    if suspended
        .as_ref()
        .map_or_else(SuspensionFailure::ended, |_| true)
    {
        crate::autosize::forget(instance_id);
        crate::egress::windows().forget_creation(instance_id, network);
    }
    let suspended = suspended.map_err(|failure| {
        lowered.give_back(facade, instance_id, &suspending, &failure);
        match &failure {
            SuspensionFailure::Managed(managed) => super::destroy::ending_error(managed),
            other => refusal(other),
        }
    })?;
    Ok(success(
        200,
        "sandbox.suspend",
        &SuspendedReport {
            instance_id: instance_id.clone(),
            state: "suspended",
            suspension_id: suspended.suspension_id,
            expires_unix: suspended.expires_unix,
            sealed_bytes: suspended.sealed_bytes,
            writes_lost: stated_since(WRITES_LOST_SINCE).then_some(suspended.writes_lost),
        },
        Some(&suspended.receipt),
    ))
}

/// Answers whose Suspension this is, or refuses one another tenant owns as if it did not exist.
fn admit<F: SandboxFacade + ?Sized>(
    facade: &mut F,
    suspension_id: &str,
    tenant: &TenantId,
) -> Result<String, SuspensionFailure> {
    let owner = facade.suspension_tenant(suspension_id)?;
    if owner == tenant.as_str() || tenant.is_platform() {
        Ok(owner)
    } else {
        Err(SuspensionFailure::Unknown)
    }
}

pub(super) fn resume<F: SandboxFacade + ?Sized>(
    facade: &mut F,
    suspension_id: &str,
    body: &[u8],
    tenant: &TenantId,
) -> Result<Response, ApiError> {
    let body = optional_body::<ResumeBody>(body)?;
    if !facade.hosts_addressable_sandboxes() {
        return Err(MissingCapability::DurableMachineHosting.error());
    }
    let named = body.instance_id;
    let repeat = Repeat {
        suspension_id,
        operation: body.operation_id.as_ref(),
        instance_id: named.as_ref(),
        tenant,
    };
    let owner = match admit(facade, suspension_id, tenant) {
        Ok(owner) => identify(Some(&owner))?,
        Err(failure) => return repeat.answer(facade, &failure),
    };
    // A repeat that names no sandbox takes up the one its first attempt was launching.
    let begun = repeat.earlier(facade)?.map(|earlier| earlier.instance_id);
    let instance_id = match named.clone().or(begun) {
        Some(instance_id) => instance_id,
        None => InstanceId::new(uuid::Uuid::new_v4().simple().to_string()).map_err(|_| {
            ApiError::internal("a generated instance identity was rejected by the facade")
        })?,
    };
    let request = ResumeRequest {
        operation_id: operation_id(body.operation_id.clone())?,
        instance_id,
        suspension_id: suspension_id.to_owned(),
        image: image(body.image)?,
        keep_alive: body.keep_alive,
    };
    let held = scope::launching(facade, &request.instance_id)?;
    let claimed = scope::claim_launch(facade, &request.instance_id, &owner)?;
    match facade.resume_suspension(&request) {
        Ok(outcome) => Ok(resumed(
            outcome.instance_id,
            suspension_id,
            &outcome.receipt,
        )),
        Err(failure) => {
            drop(held);
            if claimed {
                super::ended::give_back(facade, &request.instance_id);
            }
            repeat.answer(facade, &failure)
        }
    }
}

pub(super) fn destroy<F: SandboxFacade + ?Sized>(
    facade: &mut F,
    suspension_id: &str,
    tenant: &TenantId,
) -> Result<Response, ApiError> {
    // The platform may discard one too damaged to say whose it is.
    if !tenant.is_platform() {
        admit(facade, suspension_id, tenant).map_err(|failure| refusal(&failure))?;
    }
    facade
        .discard_suspension(suspension_id)
        .map_err(|failure| refusal(&failure))?;
    Ok(success(
        200,
        "suspension.destroy",
        &DiscardedReport {
            suspension_id: suspension_id.to_owned(),
            state: "destroyed",
        },
        None,
    ))
}

fn refusal(failure: &SuspensionFailure) -> ApiError {
    match failure {
        SuspensionFailure::Managed(failure) => managed_error(failure),
        SuspensionFailure::Unknown => ApiError::new(
            404,
            "suspension_not_found",
            "no suspension of that identity is held on this host; a resume that already succeeded \
             has spent it, and the sandbox it started may be running",
            false,
        ),
        SuspensionFailure::Expired => ApiError::new(
            410,
            "suspension_expired",
            "the suspension expired and can no longer be resumed",
            false,
        ),
        SuspensionFailure::OtherHost => ApiError::new(
            409,
            "suspension_other_host",
            "the suspension was taken on another processor, or on this one before a kernel or \
             microcode update changed what it reports, and cannot resume here as it is now",
            false,
        ),
        SuspensionFailure::NoImage => ApiError::invalid(
            "the suspension kept no image; name the image the sandbox was created from",
        ),
        SuspensionFailure::Lost(receipt) => {
            eprintln!(
                "soma-api: suspension of {} failed after the read began; the sandbox has ended",
                receipt.instance_id().as_str()
            );
            ApiError::new(
                500,
                "suspension_failed",
                "the sandbox could not be read into a suspension and has ended",
                false,
            )
        }
        SuspensionFailure::Store(detail) | SuspensionFailure::Unsealed(detail) => {
            // The detail can name host paths, so it goes to the service log and not to the caller.
            eprintln!("soma-api: suspension store: {detail}");
            ApiError::new(
                500,
                "suspension_store_failed",
                "the suspension store refused the operation",
                true,
            )
        }
    }
}
