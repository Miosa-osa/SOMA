//! Safe `.tar` and `.tar.gz` bundle archive extraction into private staging.

use std::{
    cell::Cell,
    collections::BTreeSet,
    io,
    path::{Component, Path, PathBuf},
};

use flate2::read::MultiGzDecoder;
use tar::Archive;

use super::{
    PreparedPublishError,
    ingest::{BundleBudget, MAX_BUNDLE_BYTES, classify_bundle_path, write_verified_bundle_file},
    staged_write::FileSize,
    tree::{MAX_BUNDLE_ENTRIES, verify_err},
};

/// Bytes one entry's headers may take, including long names and the map of a sparse file.
const MAX_ENTRY_METADATA_BYTES: u64 = 8 * 1024 * 1024;
/// Longest entry path accepted; every path a bundle may hold is far shorter.
const MAX_ENTRY_PATH_BYTES: usize = 4_096;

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
        extract_tar_entries(MultiGzDecoder::new(chained), destination)
    } else {
        extract_tar_entries(chained, destination)
    }
}

/// Extracts every admitted entry, bounding what the archive can make this process read or retain.
///
/// Every entry counts toward the entry bound before its path is retained, including directories
/// and skipped files. The tar reader holds long names, extended headers, and sparse maps in
/// memory, so the bytes it may take between two entry bodies are bounded as well.
fn extract_tar_entries(
    reader: impl io::Read,
    destination: &Path,
) -> Result<(), PreparedPublishError> {
    let allowance = Cell::new(MAX_ENTRY_METADATA_BYTES);
    let mut archive = Archive::new(AllowanceReader {
        inner: reader,
        allowance: &allowance,
    });
    let mut seen = BTreeSet::new();
    let mut count = 0_usize;
    let mut budget = BundleBudget::default();
    let mut skipped_bytes = 0_u64;
    // Stored bytes of a skipped entry, which the reader steps over on its way to the next header.
    let mut stepped_over = 0_u64;
    let mut entries = archive
        .entries()
        .map_err(|_| verify_err("bundle archive is not a valid tar stream"))?;
    loop {
        allowance.set(MAX_ENTRY_METADATA_BYTES.saturating_add(stepped_over));
        stepped_over = 0;
        let Some(entry) = entries.next() else {
            return Ok(());
        };
        let mut entry = entry.map_err(|_| {
            verify_err(if allowance.get() == 0 {
                "bundle archive entry metadata exceeds its allowed size bound"
            } else {
                "bundle archive entry is corrupt"
            })
        })?;
        count += 1;
        if count > MAX_BUNDLE_ENTRIES {
            return Err(verify_err("bundle archive exceeds maximum entry count"));
        }
        let entry_type = entry.header().entry_type();
        // A sparse entry reads back as the whole file, and its size is that file's size.
        let size = entry.size();
        let stored_size = if entry_type.is_gnu_sparse() {
            stored_bytes_of_sparse(&mut entry)?
        } else {
            size
        };
        let rel = normalize_archive_path(
            &entry
                .path()
                .map_err(|_| verify_err("bundle archive entry has an invalid path"))?,
        )?;
        let is_dir = entry_type.is_dir();
        if !is_dir && !entry_type.is_file() && !entry_type.is_gnu_sparse() {
            return Err(verify_err(
                "bundle archive contains a link or special entry",
            ));
        }
        if !is_dir && (rel.as_os_str().is_empty() || !seen.insert(rel.clone())) {
            return Err(verify_err(
                "bundle archive contains an empty or duplicate path",
            ));
        }
        let kind = if is_dir {
            None
        } else {
            classify_bundle_path(&rel)?
        };
        if let Some(kind) = kind {
            allowance.set(stored_size);
            let size = FileSize {
                logical: size,
                stored: stored_size,
            };
            write_verified_bundle_file(destination, &rel, kind, &mut entry, size, &mut budget)?;
            // The hole charge rests on `stored_size`, so it is checked against what was read.
            if allowance.get() != 0 {
                return Err(verify_err(
                    "bundle archive entry stores fewer bytes than it declares",
                ));
            }
            continue;
        }
        // A skipped entry is never read back, so a sparse one is not expanded and its holes
        // cost nothing: only the bytes the archive stores for it are stepped over.
        skipped_bytes = skipped_bytes
            .checked_add(stored_size)
            .filter(|total| *total <= MAX_BUNDLE_BYTES)
            .ok_or_else(|| verify_err("bundle archive skips more than the maximum total size"))?;
        stepped_over = stored_size;
    }
}

/// The bytes the archive stores for a sparse entry, which are the bytes the reader steps over.
///
/// The reader takes that count from a PAX `size` record when the entry has one and from the
/// header field otherwise, and refuses an entry whose data blocks do not add up to it. A sparse
/// entry with extended headers is refused here, so the header field is the count the reader
/// used: a record saying less would widen the next metadata allowance by bytes that are never
/// stepped over, and leave the entry's holes uncharged.
fn stored_bytes_of_sparse(
    entry: &mut tar::Entry<'_, impl io::Read>,
) -> Result<u64, PreparedPublishError> {
    let extended = entry
        .pax_extensions()
        .map_err(|_| verify_err("bundle archive entry is corrupt"))?
        .is_some();
    if extended {
        return Err(verify_err(
            "bundle archive sparse entry carries extended headers",
        ));
    }
    entry
        .header()
        .entry_size()
        .map_err(|_| verify_err("bundle archive entry is corrupt"))
}

/// Fails once the archive has taken every byte its current allowance grants.
struct AllowanceReader<'a, R> {
    inner: R,
    allowance: &'a Cell<u64>,
}

impl<R: io::Read> io::Read for AllowanceReader<'_, R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        let allowed = self.allowance.get();
        if allowed == 0 {
            return Err(io::Error::other("archive read allowance exhausted"));
        }
        let length = usize::try_from(allowed)
            .unwrap_or(usize::MAX)
            .min(buffer.len());
        let count = self.inner.read(&mut buffer[..length])?;
        self.allowance
            .set(allowed.saturating_sub(u64::try_from(count).unwrap_or(u64::MAX)));
        Ok(count)
    }
}

fn normalize_archive_path(raw: &Path) -> Result<PathBuf, PreparedPublishError> {
    if raw.as_os_str().len() > MAX_ENTRY_PATH_BYTES {
        return Err(verify_err("bundle archive path exceeds its allowed length"));
    }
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

#[cfg(all(test, target_os = "linux"))]
mod tests;
