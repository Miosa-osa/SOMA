//! The durable data volume routes of ADR 0053 Step A.
//!
//! The routes are thin on purpose: the volume store lives in the host daemon, so a handler
//! parses the request, hands it to the facade, and renders what came back. A backend with no
//! host control socket produces the missing capability, and this layer reports it as it came
//! rather than inventing an answer.

use std::time::Duration;

use soma::InstanceId;
use soma_hostd::FailureCode;

use crate::{
    envelope::ApiError,
    facade::SandboxFacade,
    failure::stated_since,
    http::response::Response,
    owners::{self, Access, Owners, Resource},
    tenant::TenantId,
    version::ApiVersion,
    volumes::{VolumeBody, VolumeFailure, VolumeOperation},
};

use super::{scope, success};

/// The longest a change of a volume waits for another one of the same volume, as long as the host
/// daemon lets a request wait for a check of its volume.
const PATIENCE: Duration = Duration::from_secs(60);
/// The version from which an attach and a read say how large the volume is.
const VOLUME_SIZE_SINCE: ApiVersion = ApiVersion::new(1, 19);

/// Serves one volume operation.
///
/// # Errors
///
/// Returns the typed refusal for a malformed body, a path that names no volume, or the failure
/// the facade reported.
pub(super) fn serve<F: SandboxFacade + ?Sized>(
    facade: &mut F,
    operation: VolumeOperation,
    path_volume: Option<String>,
    body: &[u8],
    tenant: &TenantId,
) -> Result<Response, ApiError> {
    let is_path_destroy = operation == VolumeOperation::Destroy && path_volume.is_some();
    let request = parse(operation, path_volume, body)?;
    // The volume is recorded under the tenant the request is identified as, so a body that names
    // another one is a confused caller, refused before anything is recorded or changed.
    if request
        .tenant
        .as_deref()
        .is_some_and(|named| named != tenant.as_str())
    {
        return Err(malformed());
    }
    match request.kind.as_deref() {
        Some("data") if operation != VolumeOperation::Read => {
            return super::data_volumes::serve(facade, operation, &request, tenant);
        }
        None if is_path_destroy && request.instance_id.is_empty() => {
            return super::data_volumes::serve(facade, operation, &request, tenant);
        }
        None | Some("workspace") => {
            if request.slot.is_some() || request.size_bytes.is_some() || request.read_only {
                return Err(malformed());
            }
        }
        Some(_) => return Err(malformed()),
    }
    let instance = request.instance_id.as_str();
    // An attach comes before the create of the sandbox it names, so it takes that identity too.
    // Every other operation is authorized by the volume's own owner below.
    // Held until the attach is answered, whoever owns the identity: a create or another attach that
    // fails meanwhile would forget the owner this one relies on.
    let mut held = None;
    let reserved = match operation {
        _ if instance.is_empty() => None,
        VolumeOperation::Attach => {
            let identity = InstanceId::new(instance).map_err(|_| malformed())?;
            held = Some(scope::launching(facade, &identity)?);
            scope::reserve(facade, &identity, tenant)?.then_some(identity)
        }
        _ => {
            scope::not_anothers(facade, instance, tenant)?;
            None
        }
    };
    let volume = request.volume_id.as_str();
    let admitted = |facade: &F| match operation {
        VolumeOperation::Attach => attachable(facade, volume, tenant),
        VolumeOperation::Detach | VolumeOperation::Destroy | VolumeOperation::Read => {
            scope::require(facade, Resource::Volume, volume, tenant)
        }
    };
    // One change of a volume at a time, from the look at its owner to the record of its answer. A
    // caller with no claim on the volume is refused before it waits for one, and the owner is
    // looked at again after the wait, which another change may have ended.
    let alone = admitted(facade).and_then(|()| match operation {
        VolumeOperation::Attach | VolumeOperation::Destroy => {
            let alone = changing(facade, volume)?;
            admitted(facade).map(|()| Some(alone))
        }
        VolumeOperation::Detach | VolumeOperation::Read => Ok(None),
    });
    let served = alone.and_then(|alone| {
        facade
            .volume(operation, &request)
            .map_err(|failure| {
                if operation == VolumeOperation::Attach && is_the_callers(facade, failure, &request)
                {
                    // Not recorded, it is recorded by the next attach refused this way.
                    let _ignored = scope::claim(facade, Resource::Volume, volume, tenant);
                }
                failure.refusal()
            })
            .map(|report| (report, alone))
    });
    let (mut report, _alone) = served.inspect_err(|_| {
        if let Some(identity) = &reserved {
            drop(held.take());
            super::ended::give_back(facade, identity);
        }
    })?;
    match operation {
        // Only now has the host found the volume to be this tenant's or new. An attach whose owner
        // could not be written is answered as a failure, and repeating it records the owner.
        VolumeOperation::Attach => {
            scope::claim(facade, Resource::Volume, volume, tenant)?;
            // The daemon's answer to an attach has no room for the size, so it is read, still
            // before another change of the volume. The volume is attached whatever that answers.
            if stated_since(VOLUME_SIZE_SINCE) {
                let read = facade.volume(VolumeOperation::Read, &request);
                report.size_class_gib = read.ok().and_then(|read| read.size_class_gib);
            }
        }
        VolumeOperation::Destroy => {
            scope::release(facade, Resource::Volume, volume);
            if let Ok(identity) = InstanceId::new(instance) {
                super::ended::give_back(facade, &identity);
            }
        }
        VolumeOperation::Detach | VolumeOperation::Read => {}
    }
    if !stated_since(VOLUME_SIZE_SINCE) {
        report.size_class_gib = None;
    }
    Ok(success(200, operation.name(), &report, None))
}

/// Holds `volume` for one change of it: an attach, a destroy, the start of the machine that gets it,
/// or the detach of a sandbox that ended.
pub(super) fn changing<F: SandboxFacade + ?Sized>(
    facade: &F,
    volume: &str,
) -> Result<owners::Identity, ApiError> {
    alone(facade.owners(), volume, PATIENCE)
}

/// Holds `volume` for one change of it, or refuses it as busy when another one, whose filesystem
/// tool may never end, still has it after `patience`.
fn alone(
    owners: Option<&Owners>,
    volume: &str,
    patience: Duration,
) -> Result<owners::Identity, ApiError> {
    owners::volume(owners, volume, patience)
        .map_err(|_| scope::unavailable())?
        .ok_or_else(|| VolumeFailure::Refused(FailureCode::VolumeBusy as u16).refusal())
}

/// Refuses a volume another tenant is recorded as the owner of, recording nothing.
///
/// Everything else on a volume is authorized by its owner record, so the record is written with
/// [`scope::claim`] only once the host daemon, which compares the tenant with the volume's own record,
/// has accepted the attach, or refused it for the state of a volume it found to be the caller's
/// ([`is_the_callers`]). Until then the caller has proved nothing and owns nothing.
fn attachable<F: SandboxFacade + ?Sized>(
    facade: &F,
    volume: &str,
    tenant: &TenantId,
) -> Result<(), ApiError> {
    match facade.owners() {
        Some(owners)
            if owners
                .access(Resource::Volume, volume, tenant.as_str())
                .map_err(|_| scope::unavailable())?
                == Access::Other =>
        {
            Err(scope::held(Resource::Volume))
        }
        _ => Ok(()),
    }
}

/// Whether the host refused an attach only after it found the volume to be the caller's.
///
/// The daemon compares the tenant with the volume's own record before it repairs the filesystem,
/// so a refused repair is of the caller's own volume: one whose create was interrupted, or whose
/// filesystem is beyond repair. Its tenant owns it, and may destroy it. A volume the same attach
/// failed to create is answered with the same code and is not there, so the host is asked.
fn is_the_callers<F: SandboxFacade + ?Sized>(
    facade: &mut F,
    failure: VolumeFailure,
    request: &VolumeBody,
) -> bool {
    let VolumeFailure::Refused(code) = failure else {
        return false;
    };
    matches!(
        FailureCode::from_wire(code),
        Some(FailureCode::VolumeFsckFailed | FailureCode::VolumeRepairRefused)
    ) && facade.volume(VolumeOperation::Read, request).is_ok()
}

/// Parses one volume request; a read or `DELETE /v1/volumes/{volume}` takes its identity from the path.
fn parse(
    operation: VolumeOperation,
    path_volume: Option<String>,
    body: &[u8],
) -> Result<VolumeBody, ApiError> {
    if operation == VolumeOperation::Read {
        return Ok(VolumeBody {
            volume_id: path_volume.ok_or_else(ApiError::not_found)?,
            ..VolumeBody::default()
        });
    }
    if operation == VolumeOperation::Destroy
        && let Some(path_id) = path_volume
    {
        let mut parsed = if body.iter().all(u8::is_ascii_whitespace) {
            VolumeBody::default()
        } else {
            serde_json::from_slice::<VolumeBody>(body).map_err(|_| malformed())?
        };
        if !parsed.volume_id.is_empty() && !parsed.volume_id.eq_ignore_ascii_case(&path_id) {
            return Err(malformed());
        }
        parsed.volume_id = path_id;
        return Ok(parsed);
    }
    serde_json::from_slice(body).map_err(|_| malformed())
}

fn malformed() -> ApiError {
    ApiError::new(
        400,
        "invalid_volume_request",
        "the volume request is malformed",
        false,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_read_takes_its_identity_from_the_path() {
        let body = parse(VolumeOperation::Read, Some("ab".to_owned()), b"").expect("parses");
        assert_eq!(body.volume_id, "ab");
        assert!(parse(VolumeOperation::Read, None, b"").is_err());
    }

    /// As when the first change waits for a filesystem tool that does not end.
    #[test]
    fn a_change_that_waited_too_long_for_another_is_refused_as_busy() {
        let owners = Owners::in_memory();
        let volume = "c7".repeat(16);
        let first = alone(Some(&owners), &volume, Duration::ZERO).expect("nobody has it");

        let refused = alone(Some(&owners), &volume, Duration::from_millis(50))
            .expect_err("the first one still has it");
        assert_eq!((refused.status(), refused.body().code), (409, "VolumeBusy"));

        drop(first);
        alone(Some(&owners), &volume, Duration::ZERO).expect("the refusal kept nothing");
    }

    #[test]
    fn a_body_operation_refuses_a_body_it_cannot_read() {
        assert!(parse(VolumeOperation::Detach, None, b"not json").is_err());
        let body = parse(
            VolumeOperation::Detach,
            None,
            br#"{"operation_id":"a1","instance_id":"b2","volume_id":"c3","request_fingerprint":"d4"}"#,
        )
        .expect("parses");
        assert_eq!(body.volume_id, "c3");
        assert_eq!(body.size_class_gib, 0);
    }
}
