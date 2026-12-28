//! Safe bundle directory copying and content-addressed file verification into private staging.

use std::{
    fs::{self, File, OpenOptions},
    io,
    path::{Component, Path},
};

use super::{
    PreparedPublishError, PreparedPublishErrorKind,
    reference::{MAX_PREPARED_REFERENCE_BYTES, is_canonical_hex},
    staged_write::{FileSize, copy_and_hash, require_free_space, stored_bytes},
    tree::{GENERATION_ID_MAX_BYTES, MAX_BUNDLE_ENTRIES, validate_tree_no_links, verify_err},
};
use crate::{generation::manifest::MAX_MANIFEST_BYTES, store::ledger};

/// Bound for a `publication.json` receipt file inside a bundle.
const PUBLICATION_MAX_BYTES: u64 = 4_096;
const GIB: u64 = 1024 * 1024 * 1024;
/// Maximum bytes one bundle may store, holes not counted (256 GiB).
pub(super) const MAX_BUNDLE_BYTES: u64 = 256 * GIB;
/// The largest writable disk any compiler policy admits.
const MAX_DISK_BYTES: u64 = 160 * GIB;
/// Hole bytes one file may hold: a bundle has no larger sparse file than a disk that is empty.
const MAX_FILE_HOLE_BYTES: u64 = MAX_DISK_BYTES;
/// Hole bytes all ingested files of one bundle may hold together (352 GiB).
///
/// A certified bundle carries its writable disk twice, as the empty template and as the captured
/// disk, and the memory image once, and each can be almost all holes. Holes cost the source
/// nothing, as a sparse file or as a sparse archive entry, but are still read back and hashed, so
/// without this a small bundle could declare any number of zeros for this host to hash. A
/// directory source counts every byte its filesystem does not store as a hole, which on a
/// compressing filesystem includes compressed data.
const MAX_BUNDLE_HOLE_BYTES: u64 = 2 * MAX_DISK_BYTES + soma_kvm::V5_MAX_MEMORY_BYTES;

/// What the files ingested from one bundle have used of its bounds so far.
#[derive(Default)]
pub(super) struct BundleBudget {
    bytes: u64,
    holes: u64,
}

impl BundleBudget {
    /// Charges one file before any of it is read, so a refusal costs nothing.
    fn charge(&mut self, size: FileSize) -> Result<(), PreparedPublishError> {
        self.bytes = self
            .bytes
            .checked_add(size.stored)
            .filter(|total| *total <= MAX_BUNDLE_BYTES)
            .ok_or_else(|| verify_err("bundle exceeds maximum total size"))?;
        let holes = size.logical.saturating_sub(size.stored);
        self.holes = self
            .holes
            .checked_add(holes)
            .filter(|total| holes <= MAX_FILE_HOLE_BYTES && *total <= MAX_BUNDLE_HOLE_BYTES)
            .ok_or_else(|| verify_err("bundle declares more sparse holes than allowed"))?;
        Ok(())
    }
}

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
    let mut budget = BundleBudget::default();
    let mut count = 0_usize;
    copy_dir_entries(source, source, destination, &mut count, &mut budget)
}

fn copy_dir_entries(
    root: &Path,
    current: &Path,
    destination: &Path,
    count: &mut usize,
    budget: &mut BundleBudget,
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
            copy_dir_entries(root, &path, destination, count, budget)?;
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
        let size = FileSize {
            logical: meta.len(),
            stored: stored_bytes(&meta),
        };
        write_verified_bundle_file(destination, rel, kind, &mut reader, size, budget)?;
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
        // The admission ledger records this host's inode stamps, so it means nothing elsewhere.
        ["store", "v1", ledger::LEDGER | ledger::STAGING]
        | ["snapshot", ..]
        // What the capture tool leaves beside a certified entry: the console of the machine it
        // booted, and the empty disk that machine had in the place of a durable volume.
        | ["capture-console.log" | "capture-volume.img"] => Ok(None),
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
    size: FileSize,
    budget: &mut BundleBudget,
) -> Result<(), PreparedPublishError> {
    let limit = match &kind {
        BundleFileKind::Metadata(limit) => *limit,
        BundleFileKind::Blob(_) => MAX_BUNDLE_BYTES,
    };
    if size.logical > limit {
        return Err(verify_err("bundle file exceeds its allowed size bound"));
    }
    budget.charge(size)?;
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
    require_free_space(&out, size.stored)?;
    let (written, actual_hex) = copy_and_hash(reader, &mut out, size.logical)?;
    if written != size.logical {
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

#[cfg(test)]
mod tests {
    use super::{BundleBudget, FileSize, GIB, MAX_BUNDLE_BYTES};
    use crate::generation::request::{CompilerProfile, ProfileLimits};

    fn hollow(logical: u64) -> FileSize {
        FileSize { logical, stored: 0 }
    }

    /// A certified bundle holds the template of its disk, the captured disk and the memory image,
    /// and all three are nearly empty for a machine that has just booted.
    #[test]
    fn a_captured_bundle_of_every_disk_size_a_policy_admits_fits() {
        let mut largest = 0;
        for version in 1..=u16::MAX {
            let Some(limits) = ProfileLimits::for_version(version) else {
                break;
            };
            let profile = CompilerProfile::from_policy_version(version).expect("a profile");
            for disk in profile.overlay_capacities {
                largest = largest.max(disk);
                let mut budget = BundleBudget::default();
                for file in [disk, disk, limits.max_memory_mib << 20] {
                    budget
                        .charge(hollow(file))
                        .unwrap_or_else(|error| panic!("policy {version}, {disk}: {error:?}"));
                }
            }
        }
        assert_eq!(largest, 160 * GIB);
    }

    #[test]
    fn a_bundle_is_held_to_its_holes_and_to_its_stored_bytes_together() {
        let mut budget = BundleBudget::default();
        for file in [160 * GIB, 160 * GIB, 32 * GIB] {
            budget.charge(hollow(file)).expect("within the bound");
        }
        let error = budget.charge(hollow(1)).expect_err("one hole too many");
        assert!(error.detail().contains("sparse holes"));

        let mut budget = BundleBudget::default();
        let full = |bytes| FileSize {
            logical: bytes,
            stored: bytes,
        };
        budget.charge(full(MAX_BUNDLE_BYTES)).expect("within");
        let error = budget.charge(full(1)).expect_err("one byte too many");
        assert!(error.detail().contains("total size"));
    }
}
