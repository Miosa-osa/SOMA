//! Exclusive-lock commit, idempotency, conflict detection, and publication receipt writing.

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use soma::GenerationId;

use super::{
    PreparedPublishError, PreparedPublishErrorKind, PreparedPublishOutcome,
    incoming::{INCOMING, StagingGuard, lock_incoming},
    reference::{
        MAX_PREPARED_REFERENCE_BYTES, ValidatedReference, entry_name_for_reference,
        is_published_entry_name,
    },
    stage::{GENERATION_ID, REFERENCE, STORE_DIRECTORY},
    tree::{
        GENERATION_ID_MAX_BYTES, read_bounded_file, sync_directory, verify_err, write_private_file,
    },
};
use crate::generation::{
    manifest::GenerationManifest,
    request::CompilerProfile,
    verify::{admit_installed_generation, installed_policy_version},
};

const PUBLICATION: &str = "publication.json";
const MIB: u64 = 1024 * 1024;

pub(super) fn commit_staged_entry(
    store_root: &Path,
    incoming: &Path,
    staging: &mut StagingGuard,
    reference: &ValidatedReference,
    id: GenerationId,
    manifest: GenerationManifest,
) -> Result<PreparedPublishOutcome, PreparedPublishError> {
    let lock = lock_incoming(incoming)?;

    if let Some(existing) = find_existing_claimant(store_root, reference)? {
        let existing_id = read_existing_generation_id(&existing)?;
        if existing_id == id {
            let store = existing.join(STORE_DIRECTORY);
            let version = installed_policy_version(&store, &id)
                .map_err(|_| verify_err("existing prepared entry is damaged"))?;
            let profile = CompilerProfile::from_policy_version(version)
                .ok_or_else(|| verify_err("existing prepared entry uses unsupported policy"))?;
            admit_installed_generation(&store, &id, &profile)
                .map_err(|_| verify_err("existing prepared entry failed admission"))?;
            return Ok(PreparedPublishOutcome {
                reference: reference.as_str().to_owned(),
                generation_id: id,
                manifest,
                entry_path: existing,
                created: false,
            });
        }
        return Err(PreparedPublishError::conflict(existing_id, id));
    }

    let target = store_root.join(entry_name_for_reference(reference));
    if fs::symlink_metadata(&target).is_ok() {
        return Err(PreparedPublishError::new(
            PreparedPublishErrorKind::StoreUnavailable,
            "target prepared entry path already exists without claiming this reference",
        ));
    }
    let staged_path = staging.take();
    if let Err(error) = rename_noreplace(&staged_path, &target) {
        let _ = fs::remove_dir_all(&staged_path);
        return Err(PreparedPublishError::new(
            PreparedPublishErrorKind::StoreUnavailable,
            format!("atomic publish rename failed: {error}"),
        ));
    }
    sync_directory(store_root)?;
    let _ = lock.sync_all();
    Ok(PreparedPublishOutcome {
        reference: reference.as_str().to_owned(),
        generation_id: id,
        manifest,
        entry_path: target,
        created: true,
    })
}

/// Finds the entry that already claims `reference`.
///
/// An entry whose reference file cannot be read is not evidence about the bundle being published.
/// A publisher names each entry after the reference it was published for, so a damaged entry under
/// another reference's name cannot be this claimant and is passed over. Any other damaged entry
/// may be, so the store is refused by that entry's name.
fn find_existing_claimant(
    store_root: &Path,
    reference: &ValidatedReference,
) -> Result<Option<PathBuf>, PreparedPublishError> {
    let entries = fs::read_dir(store_root).map_err(|_| {
        PreparedPublishError::new(
            PreparedPublishErrorKind::StoreUnavailable,
            "prepared store root cannot be read",
        )
    })?;
    let mut found = None;
    for entry in entries {
        let entry = entry.map_err(|_| {
            PreparedPublishError::new(
                PreparedPublishErrorKind::StoreUnavailable,
                "prepared store entry cannot be read",
            )
        })?;
        let kind = entry
            .file_type()
            .map_err(|_| verify_err("store entry type unavailable"))?;
        if kind.is_symlink() {
            return Err(verify_err("prepared store root contains a symbolic link"));
        }
        // Staging is never an entry, whether it is the publisher's own `.incoming` or a copy an
        // operator is still writing beside it under a name that starts the same way.
        let staging = entry
            .file_name()
            .as_encoded_bytes()
            .starts_with(INCOMING.as_bytes());
        if !kind.is_dir() || staging {
            continue;
        }
        let path = entry.path();
        let ref_path = path.join(REFERENCE);
        if fs::symlink_metadata(&ref_path).is_err() {
            continue;
        }
        let observed = read_bounded_file(&ref_path, MAX_PREPARED_REFERENCE_BYTES as u64)
            .ok()
            .and_then(|bytes| String::from_utf8(bytes).ok());
        let Some(observed) = observed else {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if is_published_entry_name(&name) && name != entry_name_for_reference(reference) {
                continue;
            }
            return Err(PreparedPublishError::new(
                PreparedPublishErrorKind::StoreUnavailable,
                format!("prepared store entry {name:?} has an unreadable reference file"),
            ));
        };
        if observed.trim() == reference.as_str() {
            if found.is_some() {
                return Err(PreparedPublishError::new(
                    PreparedPublishErrorKind::AmbiguousReference,
                    "multiple prepared entries already claim this reference",
                ));
            }
            found = Some(path);
        }
    }
    Ok(found)
}

fn read_existing_generation_id(entry: &Path) -> Result<GenerationId, PreparedPublishError> {
    let bytes = read_bounded_file(&entry.join(GENERATION_ID), GENERATION_ID_MAX_BYTES)?;
    let text = std::str::from_utf8(&bytes)
        .map_err(|_| verify_err("existing prepared entry has non-UTF-8 generation.id"))?
        .trim();
    GenerationId::new(text.to_owned())
        .map_err(|_| verify_err("existing prepared entry has invalid generation.id"))
}

pub(super) fn write_publication_receipt(
    staged: &Path,
    reference: &ValidatedReference,
    id: &GenerationId,
    manifest: &GenerationManifest,
) -> Result<(), PreparedPublishError> {
    let memory = manifest.shape.memory_bytes;
    let disk = manifest.template.writable_storage_bytes;
    if !memory.is_multiple_of(MIB) || !disk.is_multiple_of(MIB) {
        return Err(verify_err(
            "Generation memory and writable storage must be MiB-aligned",
        ));
    }
    let receipt = serde_json::to_vec(&serde_json::json!({
        "artifact_image_ref": reference.as_str(),
        "artifact_generation_id": id.as_str(),
        "shape": {
            "vcpus": manifest.shape.vcpu_count,
            "memory_mib": memory / MIB,
            "disk_mib": disk / MIB,
        },
    }))
    .map_err(|_| verify_err("publication receipt serialization failed"))?;
    write_private_file(&staged.join(PUBLICATION), &receipt)
}

#[cfg(target_os = "linux")]
fn rename_noreplace(from: &Path, to: &Path) -> io::Result<()> {
    rustix::fs::renameat_with(
        rustix::fs::CWD,
        from,
        rustix::fs::CWD,
        to,
        rustix::fs::RenameFlags::NOREPLACE,
    )
    .map_err(Into::into)
}

#[cfg(not(target_os = "linux"))]
fn rename_noreplace(from: &Path, to: &Path) -> io::Result<()> {
    if fs::symlink_metadata(to).is_ok() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "prepared entry already exists",
        ));
    }
    fs::rename(from, to)
}
