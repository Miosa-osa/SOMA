//! Answering a compile request from the entry that already claims its reference.
//!
//! A local compile captures a fresh memory snapshot, and the Generation identity binds that
//! snapshot, so compiling one source twice yields two identities and the second is refused as a
//! conflict. A caller whose first request outlived its own timeout would therefore wait minutes
//! for a refusal, and never be told which Generation was installed. Such a repeat is answered
//! here instead, before anything is compiled.
//!
//! The answer is given only when the entry is shown to be what the request asks for. A request
//! asks for it by pinning its reference to a digest, by naming the Generation identity it
//! expects, or by setting `reuse_existing`. None of the three is taken on trust: the machine
//! shape is compared in full, and the source the request names is read and must be the one the
//! entry was certified from. The OCI manifest of a layout, and the one generated around a rootfs
//! archive, are settled by the source bytes alone, and the entry records the digest of the
//! manifest it was compiled from, so the two are compared. A source that is another one, or
//! that cannot be read, answers nothing and the request is compiled as before.
//!
//! The guest kernel and the guest agent of the entry are not compared with the host's own: the
//! reference stays claimed by the entry, so a compile with newer ones would end in a conflict.

use std::path::Path;

use soma::{GenerationId, OciDigest, OciPlatform};
use soma_generation::{
    ImportLimits, OciSelection, prepared::rootfs_tar_digests, resolve_layout_image,
    select_compiler_profile,
};

use super::{
    super::scan::{find, summary_from},
    compile_local::requested_shape,
};
use crate::prepared_publish::{
    PublishPreparedError, PublishPreparedOutcome, PublishPreparedRequest,
};

const MIB: u64 = 1024 * 1024;

/// The installed entry for this compile request, when it already answers the request.
///
/// # Errors
///
/// Returns [`PublishPreparedError::VerificationFailed`] when the rootfs archive is not the one
/// whose digest the request states. An entry never answers for an archive the caller did not
/// hash, and the compile would refuse the same request for the same reason.
pub(super) fn answer(
    root: &Path,
    request: &PublishPreparedRequest,
    expected_id: Option<&GenerationId>,
) -> Result<Option<PublishPreparedOutcome>, PublishPreparedError> {
    let pinned = request.reference.contains('@');
    if !(pinned || request.reuse_existing || expected_id.is_some()) {
        return Ok(None);
    }
    // An entry that is missing, damaged or ambiguous answers nothing, and the compile that
    // follows reports whatever is wrong with the store.
    let Ok(found) = find(Some(root), &request.reference) else {
        return Ok(None);
    };
    if expected_id.is_some_and(|expected| expected != &found.id) {
        return Ok(None);
    }
    let shape = requested_shape(request);
    let Ok(profile) = select_compiler_profile(&shape) else {
        return Ok(None);
    };
    // Each right-hand side is the value a compile of this shape writes into the manifest.
    let manifest = &found.manifest;
    let same_shape = manifest.shape.vcpu_count == shape.vcpus
        && Some(manifest.shape.memory_bytes) == shape.memory_mib.checked_mul(MIB)
        && manifest.shape.hotplug_bytes == profile.hotplug_bytes
        && Some(manifest.template.writable_storage_bytes) == shape.disk_mib.checked_mul(MIB)
        && manifest.template.ttl_seconds == shape.ttl_seconds
        && manifest.compiler_policy_version == profile.policy_version;
    if !same_shape {
        return Ok(None);
    }
    let Some(source) = source_manifest_digest(request)? else {
        return Ok(None);
    };
    Ok(
        (source == manifest.source.oci_manifest_digest.to_oci()).then(|| PublishPreparedOutcome {
            summary: summary_from(&found),
            created: false,
        }),
    )
}

/// The digest of the OCI manifest a compile of the request's source would be certified from, or
/// `None` when the source cannot be read, which the compile that follows reports.
fn source_manifest_digest(
    request: &PublishPreparedRequest,
) -> Result<Option<OciDigest>, PublishPreparedError> {
    if let Some(layout) = request.oci_layout_path.as_deref() {
        let platform = OciPlatform::linux_amd64();
        return Ok(resolve_layout_image(
            Path::new(layout),
            OciSelection::Platform(&platform),
            ImportLimits::default(),
        )
        .ok()
        .map(|image| image.manifest_digest().clone()));
    }
    let Some(archive) = request.rootfs_tar_path.as_deref() else {
        return Ok(None);
    };
    let Ok(digests) = rootfs_tar_digests(Path::new(archive)) else {
        return Ok(None);
    };
    if let Some(stated) = request.rootfs_tar_sha256.as_deref() {
        let Ok(stated) = OciDigest::parse(stated) else {
            return Ok(None);
        };
        if stated != digests.archive {
            return Err(PublishPreparedError::VerificationFailed(format!(
                "the rootfs archive is {} rather than the digest the request states",
                digests.archive.as_str()
            )));
        }
    }
    Ok(Some(digests.manifest))
}
