//! The durable data volume routes of ADR 0053 Step A.
//!
//! The routes are thin on purpose: the volume store lives in the host daemon, so a handler
//! parses the request, hands it to the facade, and renders what came back. A backend with no
//! host control socket produces the missing capability, and this layer reports it as it came
//! rather than inventing an answer.

use soma::InstanceId;

use crate::{
    envelope::ApiError,
    facade::SandboxFacade,
    http::response::Response,
    owners::Resource,
    tenant::TenantId,
    volumes::{VolumeBody, VolumeOperation},
};

use super::{scope, success};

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
    let instance = request.instance_id.as_str();
    // An attach comes before the create of the sandbox it names, so it takes that identity too.
    // Every other operation is authorized by the volume's own owner below.
    let reserved = match operation {
        _ if instance.is_empty() => false,
        VolumeOperation::Attach => {
            let identity = InstanceId::new(instance).map_err(|_| malformed())?;
            scope::reserve(facade, &identity, tenant)?
        }
        _ => {
            scope::not_anothers(facade, instance, tenant)?;
            false
        }
    };
    let volume = request.volume_id.as_str();
    let claimed = if operation == VolumeOperation::Attach {
        scope::claim(facade, Resource::Volume, volume, tenant)
    } else {
        scope::require(facade, Resource::Volume, volume, tenant).map(|()| false)
    };
    let give_back = |facade: &mut F, claimed: bool| {
        if reserved {
            scope::release(facade, Resource::Sandbox, instance);
        }
        if claimed {
            scope::release(facade, Resource::Volume, volume);
        }
    };
    let claimed = claimed.inspect_err(|_| give_back(facade, false))?;
    let report = facade.volume(operation, &request).map_err(|failure| {
        give_back(facade, claimed);
        failure.refusal()
    })?;
    if operation == VolumeOperation::Destroy {
        scope::release(facade, Resource::Volume, volume);
    }
    Ok(success(200, operation.name(), &report, None))
}

/// Parses one volume request; a read takes its identity from the path and carries no body.
fn parse(
    operation: VolumeOperation,
    path_volume: Option<String>,
    body: &[u8],
) -> Result<VolumeBody, ApiError> {
    if operation.has_body() {
        return serde_json::from_slice(body).map_err(|_| malformed());
    }
    Ok(VolumeBody {
        operation_id: String::new(),
        instance_id: String::new(),
        volume_id: path_volume.ok_or_else(ApiError::not_found)?,
        request_fingerprint: String::new(),
        size_class_gib: 0,
        generation_id: None,
        tenant: None,
    })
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
