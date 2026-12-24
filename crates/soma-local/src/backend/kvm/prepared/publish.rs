//! KVM host implementation of prepared Generation publication and cache refresh.

mod compile_local;
mod existing;
#[cfg(test)]
mod tests;

use std::path::Path;

use soma::GenerationId;
use soma_generation::{
    PreparedBundleSource, PreparedPublishError, PreparedPublishErrorKind, PreparedPublishOutcome,
    publish_prepared_bundle,
};

use super::{
    PreparedError,
    cache::generations,
    scan::{find, store_root, summary_from},
};
use crate::prepared_publish::{
    PublishPreparedError, PublishPreparedOutcome, PublishPreparedRequest, decode_base64,
};

/// Verifies and publishes (or locally compiles, certifies, and publishes) a prepared Generation
/// into `SOMA_GENERATION_STORE`, then refreshes the in-process prepared cache.
pub(crate) fn publish(
    request: &PublishPreparedRequest,
) -> Result<PublishPreparedOutcome, PublishPreparedError> {
    let root = store_root().ok_or(PublishPreparedError::Unsupported)?;
    publish_in(&root, request)
}

pub(super) fn publish_in(
    root: &Path,
    request: &PublishPreparedRequest,
) -> Result<PublishPreparedOutcome, PublishPreparedError> {
    publish_with(root, request, compile_local::compile_and_publish)
}

/// [`publish_in`] with the compile step supplied, so what surrounds a compile can be exercised
/// on a host that cannot run one.
fn publish_with(
    root: &Path,
    request: &PublishPreparedRequest,
    compile: impl FnOnce(
        &Path,
        &PublishPreparedRequest,
        Option<&GenerationId>,
    ) -> Result<PreparedPublishOutcome, PublishPreparedError>,
) -> Result<PublishPreparedOutcome, PublishPreparedError> {
    let expected_id = request
        .generation_id
        .as_deref()
        .map(|text| {
            GenerationId::new(text.to_owned()).map_err(|_| {
                PublishPreparedError::InvalidSource(
                    "generation_id must be sha256:<64 lowercase hex digits>".to_owned(),
                )
            })
        })
        .transpose()?;

    let outcome = if let Some(path) = request.bundle_path.as_deref() {
        publish_prepared_bundle(
            root,
            &request.reference,
            expected_id.as_ref(),
            &PreparedBundleSource::Directory(Path::new(path)),
        )
        .map_err(|error| map_generation_error(&request.reference, &error))?
    } else if let Some(path) = request.bundle_archive_path.as_deref() {
        publish_prepared_bundle(
            root,
            &request.reference,
            expected_id.as_ref(),
            &PreparedBundleSource::ArchiveFile(Path::new(path)),
        )
        .map_err(|error| map_generation_error(&request.reference, &error))?
    } else if let Some(encoded) = request.bundle_archive_base64.as_deref() {
        let bytes = decode_base64(encoded)?;
        publish_prepared_bundle(
            root,
            &request.reference,
            expected_id.as_ref(),
            &PreparedBundleSource::ArchiveBytes(&bytes),
        )
        .map_err(|error| map_generation_error(&request.reference, &error))?
    } else {
        // A compile takes minutes and its result is not reproducible, so a repeat is answered
        // from the entry the first one installed rather than by compiling a rival to it.
        if let Some(installed) = existing::answer(root, request, expected_id.as_ref())? {
            return Ok(installed);
        }
        match compile(root, request, expected_id.as_ref()) {
            Ok(outcome) => outcome,
            // Another compile of the same reference committed while this one ran. Its entry
            // answers under the same conditions as before the compile, and otherwise the
            // conflict stands.
            Err(conflict @ PublishPreparedError::ReferenceConflict { .. }) => {
                return match existing::answer(root, request, expected_id.as_ref()) {
                    Ok(Some(installed)) => Ok(installed),
                    Ok(None) | Err(_) => Err(conflict),
                };
            }
            Err(error) => return Err(error),
        }
    };

    // Invalidate any prior cached entry for this reference and re-admit through the exact launch
    // lookup path so catalog, prewarm, and create requests resolve it immediately.
    generations().invalidate(&(root.to_path_buf(), outcome.reference.clone()));
    let admitted = find(Some(root), &outcome.reference).map_err(|error| {
        PublishPreparedError::StoreUnavailable(format!(
            "published Generation could not be admitted: {}",
            prepared_error_detail(&error)
        ))
    })?;
    Ok(PublishPreparedOutcome {
        summary: summary_from(&admitted),
        created: outcome.created,
    })
}

pub(super) fn map_generation_error(
    reference: &str,
    error: &PreparedPublishError,
) -> PublishPreparedError {
    match error.kind() {
        PreparedPublishErrorKind::InvalidReference => {
            PublishPreparedError::InvalidReference(error.detail().to_owned())
        }
        PreparedPublishErrorKind::InvalidSource => {
            PublishPreparedError::InvalidSource(error.detail().to_owned())
        }
        PreparedPublishErrorKind::VerificationFailed => {
            PublishPreparedError::VerificationFailed(error.detail().to_owned())
        }
        PreparedPublishErrorKind::ReferenceConflict => PublishPreparedError::ReferenceConflict {
            reference: reference.to_owned(),
            existing_generation_id: error
                .existing_generation_id()
                .map_or_else(String::new, |id| id.as_str().to_owned()),
            requested_generation_id: error
                .requested_generation_id()
                .map_or_else(String::new, |id| id.as_str().to_owned()),
        },
        PreparedPublishErrorKind::AmbiguousReference => {
            PublishPreparedError::AmbiguousReference(error.detail().to_owned())
        }
        PreparedPublishErrorKind::StoreUnavailable => {
            PublishPreparedError::StoreUnavailable(error.detail().to_owned())
        }
        PreparedPublishErrorKind::CompileFailed => {
            PublishPreparedError::CompileFailed(error.detail().to_owned())
        }
    }
}

const fn prepared_error_detail(error: &PreparedError) -> &'static str {
    match error {
        PreparedError::StoreUnset | PreparedError::StoreUnreadable => "store_unavailable",
        PreparedError::NotPrepared => "not_prepared",
        PreparedError::Ambiguous => "ambiguous",
        PreparedError::Uncertified => "uncertified",
        PreparedError::Linked => "linked",
        PreparedError::Damaged => "damaged",
    }
}
