//! Private `.incoming` staging and full cryptographic verification before atomic commit.

use std::{
    fs::{self, File},
    io::Cursor,
    path::Path,
};

use soma::GenerationId;

use super::{
    PreparedBundleSource, PreparedPublishError, PreparedPublishErrorKind, PreparedPublishOutcome,
    archive::extract_bundle_archive_safely,
    commit::{commit_staged_entry, write_publication_receipt},
    incoming::{StagingGuard, ensure_incoming_dir},
    ingest::copy_bundle_dir_safely,
    reference::{MAX_PREPARED_REFERENCE_BYTES, ValidatedReference, validate_prepared_reference},
    tree::{
        GENERATION_ID_MAX_BYTES, read_bounded_file, require_real_dir, validate_tree_no_links,
        verify_err, write_private_file,
    },
    verify_pinned_digest,
};
use crate::generation::{
    manifest::{GenerationManifest, MAX_MANIFEST_BYTES, decode_candidate},
    request::CompilerProfile,
    verify::{admit_installed_generation, installed_policy_version, verify_generation},
};

pub(super) const GENERATION_ID: &str = "generation.id";
pub(super) const REFERENCE: &str = "reference";
pub(super) const STORE_DIRECTORY: &str = "store";
const CANDIDATE: &str = "candidate.somacan";

/// Stages, cryptographically verifies, synchronizes, and atomically publishes a certified
/// Generation bundle into `store_root`.
///
/// Re-publishing the exact same `(reference, generation_id)` is idempotent (`created == false`).
/// Publishing a different `generation_id` for an already-claimed `reference` fails closed with
/// [`PreparedPublishErrorKind::ReferenceConflict`] without modifying the existing entry.
/// Any failure cleans up its staging directory under `.incoming` and leaves `store_root` clean.
///
/// # Errors
///
/// Returns a typed [`PreparedPublishError`] describing why validation, verification, locking, or
/// atomic publication failed.
pub fn publish_prepared_bundle(
    store_root: &Path,
    reference: &str,
    expected_id: Option<&GenerationId>,
    source: &PreparedBundleSource<'_>,
) -> Result<PreparedPublishOutcome, PreparedPublishError> {
    let reference = validate_prepared_reference(reference)?;
    let incoming = ensure_incoming_dir(store_root)?;
    let mut staging = StagingGuard::create_in_incoming(&incoming)?;
    match source {
        PreparedBundleSource::Directory(path) => copy_bundle_dir_safely(path, staging.path())?,
        PreparedBundleSource::ArchiveFile(path) => {
            let meta = fs::symlink_metadata(path).map_err(|_| {
                PreparedPublishError::new(
                    PreparedPublishErrorKind::InvalidSource,
                    "bundle archive file does not exist or cannot be described",
                )
            })?;
            if meta.file_type().is_symlink() || !meta.is_file() {
                return Err(verify_err(
                    "bundle archive path must be a regular non-symlink file",
                ));
            }
            let file = File::open(path).map_err(|_| {
                PreparedPublishError::new(
                    PreparedPublishErrorKind::InvalidSource,
                    "bundle archive file cannot be opened",
                )
            })?;
            extract_bundle_archive_safely(file, staging.path())?;
        }
        PreparedBundleSource::ArchiveBytes(bytes) => {
            extract_bundle_archive_safely(Cursor::new(*bytes), staging.path())?;
        }
    }
    let (id, manifest) = verify_staged_entry(staging.path(), &reference, expected_id)?;
    commit_staged_entry(
        store_root,
        &incoming,
        &mut staging,
        &reference,
        id,
        manifest,
    )
}

fn verify_staged_entry(
    staged: &Path,
    reference: &ValidatedReference,
    expected_id: Option<&GenerationId>,
) -> Result<(GenerationId, GenerationManifest), PreparedPublishError> {
    validate_tree_no_links(staged, false)?;
    let id_bytes = read_bounded_file(&staged.join(GENERATION_ID), GENERATION_ID_MAX_BYTES)?;
    let id_text = std::str::from_utf8(&id_bytes)
        .map_err(|_| verify_err("generation.id is not valid UTF-8"))?
        .trim();
    let id = GenerationId::new(id_text.to_owned())
        .map_err(|_| verify_err("generation.id is not a canonical sha256 identity"))?;
    if let Some(expected) = expected_id
        && expected != &id
    {
        return Err(verify_err(
            "staged generation.id does not match requested generation_id",
        ));
    }
    write_private_file(&staged.join(GENERATION_ID), id.as_str().as_bytes())?;

    let ref_path = staged.join(REFERENCE);
    if fs::symlink_metadata(&ref_path).is_ok() {
        let existing_bytes = read_bounded_file(&ref_path, MAX_PREPARED_REFERENCE_BYTES as u64)?;
        let existing_text = std::str::from_utf8(&existing_bytes)
            .map_err(|_| verify_err("staged reference file is not valid UTF-8"))?
            .trim();
        if existing_text != reference.as_str() {
            return Err(verify_err(
                "staged reference file does not match requested reference",
            ));
        }
    }
    write_private_file(&ref_path, reference.as_str().as_bytes())?;

    let candidate_path = staged.join(CANDIDATE);
    if fs::symlink_metadata(&candidate_path).is_ok() {
        let bytes = read_bounded_file(&candidate_path, MAX_MANIFEST_BYTES as u64)?;
        decode_candidate(&bytes)
            .map_err(|_| verify_err("staged candidate.somacan failed canonical decode"))?;
    }

    let store = staged.join(STORE_DIRECTORY);
    require_real_dir(&store, "staged artifact store")?;
    let version = installed_policy_version(&store, &id)
        .map_err(|_| verify_err("staged Generation manifest is missing or corrupt"))?;
    let profile = CompilerProfile::from_policy_version(version)
        .ok_or_else(|| verify_err("staged Generation declares an unsupported compiler policy"))?;
    let verified = verify_generation(&store, &id, &profile).map_err(|error| {
        verify_err(&format!(
            "full cryptographic Generation verification failed: {error}"
        ))
    })?;
    verify_pinned_digest(
        reference,
        &verified.manifest.source.oci_manifest_digest.to_oci(),
    )?;
    let admitted = admit_installed_generation(&store, &id, &profile)
        .map_err(|_| verify_err("staged Generation failed launch admission verification"))?;
    if admitted.manifest != verified.manifest {
        return Err(verify_err(
            "admitted manifest disagrees with verified manifest",
        ));
    }
    write_publication_receipt(staged, reference, &id, &verified.manifest)?;
    validate_tree_no_links(staged, true)?;
    Ok((id, verified.manifest))
}
