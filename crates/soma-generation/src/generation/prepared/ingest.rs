//! Safe bundle directory copying and content-addressed file verification into private staging.

use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write as _},
    path::{Component, Path},
};

use sha2::{Digest as _, Sha256};

use super::{
    PreparedPublishError, PreparedPublishErrorKind,
    reference::MAX_PREPARED_REFERENCE_BYTES,
    tree::{GENERATION_ID_MAX_BYTES, MAX_BUNDLE_ENTRIES, validate_tree_no_links, verify_err},
};
use crate::generation::{artifacts::Sha256Digest, manifest::MAX_MANIFEST_BYTES};

/// Bound for a `publication.json` receipt file inside a bundle.
const PUBLICATION_MAX_BYTES: u64 = 4_096;
/// Maximum total bytes accepted from one staged bundle archive (256 GiB).
const MAX_BUNDLE_BYTES: u64 = 256 * 1024 * 1024 * 1024;

/// Copies a staged bundle directory into `destination`, refusing symlinks, special files,
/// hard-linked files, unexpected files, and content-addressed digest mismatches.
pub(super) fn copy_bundle_dir_safely(
    source: &Path,
    destination: &Path,
) -> Result<(), PreparedPublishError> {
    let meta = fs::symlink_metadata(source).map_err(|_| {
        PreparedPublishError::new(
            PreparedPublishErrorKind::InvalidSource,
            "bundle directory does not exist or cannot be described",
        )
    })?;
    if meta.file_type().is_symlink() {
        return Err(verify_err("bundle directory must not be a symbolic link"));
    }
    if !meta.is_dir() {
        return Err(PreparedPublishError::new(
            PreparedPublishErrorKind::InvalidSource,
            "bundle path is not a directory",
        ));
    }
    validate_tree_no_links(source, false)?;
    let mut total_bytes = 0_u64;
    let mut count = 0_usize;
    copy_dir_entries(source, source, destination, &mut count, &mut total_bytes)
}

fn copy_dir_entries(
    root: &Path,
    current: &Path,
    destination: &Path,
    count: &mut usize,
    total_bytes: &mut u64,
) -> Result<(), PreparedPublishError> {
    let entries =
        fs::read_dir(current).map_err(|_| verify_err("bundle directory cannot be read"))?;
    for entry in entries {
        let path = entry
            .map_err(|_| verify_err("bundle entry cannot be read"))?
            .path();
        let rel = path
            .strip_prefix(root)
            .map_err(|_| verify_err("invalid bundle path"))?;
        let meta =
            fs::symlink_metadata(&path).map_err(|_| verify_err("entry cannot be described"))?;
        if meta.file_type().is_symlink() {
            return Err(verify_err("bundle contains a symbolic link"));
        }
        if meta.is_dir() {
            if matches!(rel.to_str(), Some("snapshot")) {
                continue;
            }
            copy_dir_entries(root, &path, destination, count, total_bytes)?;
            continue;
        }
        if !meta.is_file() {
            return Err(verify_err("bundle contains a non-regular file"));
        }
        let Some(kind) = classify_bundle_path(rel)? else {
            continue;
        };
        *count = count
            .checked_add(1)
            .ok_or_else(|| verify_err("bundle entry count overflow"))?;
        if *count > MAX_BUNDLE_ENTRIES {
            return Err(verify_err("bundle exceeds maximum entry count"));
        }
        let mut reader =
            File::open(&path).map_err(|_| verify_err("bundle file cannot be opened"))?;
        write_verified_bundle_file(destination, rel, kind, &mut reader, meta.len(), total_bytes)?;
    }
    Ok(())
}

pub(super) enum BundleFileKind {
    Metadata(u64),
    Blob(String),
}

pub(super) fn classify_bundle_path(
    rel: &Path,
) -> Result<Option<BundleFileKind>, PreparedPublishError> {
    let parts: Vec<&str> = rel
        .components()
        .map(|component| match component {
            Component::Normal(part) => part
                .to_str()
                .ok_or_else(|| verify_err("non-UTF-8 bundle path")),
            _ => Err(verify_err(
                "bundle path contains traversal or root component",
            )),
        })
        .collect::<Result<_, _>>()?;
    match parts.as_slice() {
        ["generation.id"] => Ok(Some(BundleFileKind::Metadata(GENERATION_ID_MAX_BYTES))),
        ["reference"] => Ok(Some(BundleFileKind::Metadata(
            MAX_PREPARED_REFERENCE_BYTES as u64,
        ))),
        ["candidate.somacan"] => Ok(Some(BundleFileKind::Metadata(MAX_MANIFEST_BYTES as u64))),
        ["publication.json"] => Ok(Some(BundleFileKind::Metadata(PUBLICATION_MAX_BYTES))),
        ["store", "v1", "blobs", "sha256", hex] if is_canonical_hex(hex) => {
            Ok(Some(BundleFileKind::Blob((*hex).to_owned())))
        }
        ["store", "v1", "ledger"] | ["snapshot", ..] => Ok(None),
        _ => Err(verify_err(
            "bundle contains an unexpected or disallowed path",
        )),
    }
}

pub(super) fn write_verified_bundle_file(
    destination: &Path,
    rel: &Path,
    kind: BundleFileKind,
    reader: &mut impl io::Read,
    declared_size: u64,
    total_bytes: &mut u64,
) -> Result<(), PreparedPublishError> {
    let limit = match &kind {
        BundleFileKind::Metadata(limit) => *limit,
        BundleFileKind::Blob(_) => MAX_BUNDLE_BYTES,
    };
    if declared_size > limit {
        return Err(verify_err("bundle file exceeds its allowed size bound"));
    }
    *total_bytes = total_bytes
        .checked_add(declared_size)
        .filter(|total| *total <= MAX_BUNDLE_BYTES)
        .ok_or_else(|| verify_err("bundle exceeds maximum total size"))?;
    let target = destination.join(rel);
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)
            .map_err(|_| verify_err("staging directory cannot be created"))?;
    }
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let mut out = options
        .open(&target)
        .map_err(|_| verify_err("staging file cannot be created"))?;
    let (written, actual_hex) = copy_and_hash(reader, &mut out, declared_size)?;
    if written != declared_size {
        return Err(verify_err("bundle file was truncated while reading"));
    }
    if let BundleFileKind::Blob(expected_hex) = kind {
        if actual_hex != expected_hex {
            return Err(verify_err("staged blob digest disagrees with blob name"));
        }
        let mut perms = out
            .metadata()
            .map_err(|_| verify_err("blob metadata error"))?
            .permissions();
        perms.set_readonly(true);
        out.set_permissions(perms)
            .map_err(|_| verify_err("blob readonly error"))?;
    }
    out.sync_all()
        .map_err(|_| verify_err("staging file sync failed"))
}

fn copy_and_hash(
    reader: &mut impl io::Read,
    writer: &mut File,
    max_bytes: u64,
) -> Result<(u64, String), PreparedPublishError> {
    let mut hasher = Sha256::new();
    let mut buffer = vec![0_u8; 64 * 1024];
    let mut total = 0_u64;
    loop {
        let count = reader
            .read(&mut buffer)
            .map_err(|_| verify_err("bundle read failed"))?;
        if count == 0 {
            break;
        }
        total = total
            .checked_add(u64::try_from(count).unwrap_or(u64::MAX))
            .filter(|size| *size <= max_bytes)
            .ok_or_else(|| verify_err("bundle file exceeded declared size"))?;
        hasher.update(&buffer[..count]);
        writer
            .write_all(&buffer[..count])
            .map_err(|_| verify_err("staging write failed"))?;
    }
    let mut digest = [0_u8; 32];
    digest.copy_from_slice(hasher.finalize().as_ref());
    let hex = Sha256Digest::from_bytes(digest).to_string();
    Ok((
        total,
        hex.strip_prefix("sha256:")
            .expect("canonical hex")
            .to_owned(),
    ))
}

fn is_canonical_hex(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
