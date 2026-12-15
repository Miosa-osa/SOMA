//! Safe `.tar` and `.tar.gz` bundle archive extraction into private staging.

use std::{
    collections::BTreeSet,
    io,
    path::{Component, Path, PathBuf},
};

use flate2::read::GzDecoder;
use tar::Archive;

use super::{
    PreparedPublishError,
    ingest::{classify_bundle_path, write_verified_bundle_file},
    tree::{MAX_BUNDLE_ENTRIES, verify_err},
};

/// Extracts a `.tar` or `.tar.gz` bundle archive safely into `destination`.
pub(super) fn extract_bundle_archive_safely(
    mut reader: impl io::Read,
    destination: &Path,
) -> Result<(), PreparedPublishError> {
    let mut head = [0_u8; 2];
    let n = reader
        .read(&mut head)
        .map_err(|_| verify_err("bundle archive could not be read"))?;
    let chained = io::Read::chain(io::Cursor::new(head[..n].to_vec()), reader);
    if n == 2 && head == [0x1f, 0x8b] {
        extract_tar_entries(GzDecoder::new(chained), destination)
    } else {
        extract_tar_entries(chained, destination)
    }
}

fn extract_tar_entries(
    reader: impl io::Read,
    destination: &Path,
) -> Result<(), PreparedPublishError> {
    let mut archive = Archive::new(reader);
    let mut seen = BTreeSet::new();
    let mut count = 0_usize;
    let mut total_bytes = 0_u64;
    let entries = archive
        .entries()
        .map_err(|_| verify_err("bundle archive is not a valid tar stream"))?;
    for entry in entries {
        let mut entry = entry.map_err(|_| verify_err("bundle archive entry is corrupt"))?;
        let entry_type = entry.header().entry_type();
        let rel = normalize_archive_path(
            &entry
                .path()
                .map_err(|_| verify_err("bundle archive entry has an invalid path"))?,
        )?;
        if entry_type.is_dir() {
            continue;
        }
        if !entry_type.is_file() {
            return Err(verify_err(
                "bundle archive contains a link or special entry",
            ));
        }
        if rel.as_os_str().is_empty() || !seen.insert(rel.clone()) {
            return Err(verify_err(
                "bundle archive contains an empty or duplicate path",
            ));
        }
        let Some(kind) = classify_bundle_path(&rel)? else {
            continue;
        };
        count = count
            .checked_add(1)
            .ok_or_else(|| verify_err("bundle archive entry count overflow"))?;
        if count > MAX_BUNDLE_ENTRIES {
            return Err(verify_err("bundle archive exceeds maximum entry count"));
        }
        let size = entry
            .header()
            .size()
            .map_err(|_| verify_err("bundle entry has invalid size"))?;
        write_verified_bundle_file(destination, &rel, kind, &mut entry, size, &mut total_bytes)?;
    }
    Ok(())
}

fn normalize_archive_path(raw: &Path) -> Result<PathBuf, PreparedPublishError> {
    let mut normalized = PathBuf::new();
    for component in raw.components() {
        match component {
            Component::CurDir => {}
            Component::Normal(part) => normalized.push(part),
            _ => return Err(verify_err("bundle archive path escapes staging root")),
        }
    }
    Ok(normalized)
}
