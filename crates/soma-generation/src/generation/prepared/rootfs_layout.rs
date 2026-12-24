//! Wraps one custom rootfs `.tar` or `.tar.gz` archive into a content-addressed OCI layout so it
//! passes through SOMA's full OCI import and hostile rootfs normalization pipeline.

use std::{
    fs::{self, File, OpenOptions},
    io::{Read as _, Seek as _, Write as _},
    path::Path,
};

use flate2::read::MultiGzDecoder;
use sha2::{Digest as _, Sha256};
use soma::OciDigest;

use self::source::open_archive;
use super::{PreparedPublishError, PreparedPublishErrorKind, tree::verify_err};
use crate::generation::artifacts::Sha256Digest;

mod source;

const MAX_ROOTFS_ARCHIVE_BYTES: u64 = 16 * 1024 * 1024 * 1024;
const TAR_MEDIA_TYPE: &str = "application/vnd.oci.image.layer.v1.tar";
const GZIP_TAR_MEDIA_TYPE: &str = "application/vnd.oci.image.layer.v1.tar+gzip";
const CONFIG_MEDIA_TYPE: &str = "application/vnd.oci.image.config.v1+json";
const MANIFEST_MEDIA_TYPE: &str = "application/vnd.oci.image.manifest.v1+json";

/// Builds a single-layer `linux/amd64` OCI 1.1 image layout in `out_layout` from one custom
/// rootfs `.tar` or `.tar.gz` archive file, returning the resulting OCI manifest digest.
///
/// The source path must be a regular non-symlink file. It is opened once, and it is that open
/// file which is checked and hashed. The layer bytes are streamed directly into
/// `blobs/sha256/<digest>` while computing both the blob digest and the uncompressed tar `diff_id`,
/// so the layout passes [`crate::import_oci_layout`] and [`crate::normalize_oci_rootfs`] without
/// loading the rootfs into memory.
///
/// # Errors
///
/// Returns [`PreparedPublishErrorKind::InvalidSource`] when `rootfs_tar` is missing or not a
/// regular file, [`PreparedPublishErrorKind::VerificationFailed`] when it is a symlink or exceeds
/// bounds, and [`PreparedPublishErrorKind::CompileFailed`] on I/O or gzip decompression failure.
pub fn build_oci_layout_from_rootfs_tar(
    rootfs_tar: &Path,
    out_layout: &Path,
) -> Result<OciDigest, PreparedPublishError> {
    wrap_rootfs_tar(rootfs_tar, out_layout).map(|wrapped| wrapped.manifest_digest)
}

/// The two digests the bytes of one rootfs archive settle.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RootfsTarDigests {
    /// The SHA-256 of the archive file's own bytes.
    pub archive: OciDigest,
    /// The digest of the OCI manifest SOMA generates around the archive, which a Generation
    /// compiled from it records as its source and a digest-pinned reference must equal.
    pub manifest: OciDigest,
}

/// Reads one rootfs `.tar` or `.tar.gz` archive and reports its digests without writing a layout.
///
/// The generated manifest is a function of the archive bytes alone, so this answers which
/// manifest a compile of the archive would be certified from for the cost of hashing it.
///
/// # Errors
///
/// Returns the refusals of [`build_oci_layout_from_rootfs_tar`].
pub fn rootfs_tar_digests(rootfs_tar: &Path) -> Result<RootfsTarDigests, PreparedPublishError> {
    let mut file = open_archive(rootfs_tar)?;
    let (compressed, archive, size) = stream_layer(&mut file, None)?;
    let diff_id = if compressed {
        // The same open file is read again, so both digests are of the same bytes.
        file.rewind()
            .map_err(|_| compile_err("failed to read rootfs tar"))?;
        hash_gunzip(file)?
    } else {
        archive.clone()
    };
    let documents = LayoutDocuments::of(compressed, &archive, size, &diff_id)?;
    Ok(RootfsTarDigests {
        manifest: Sha256Digest::of(&documents.manifest).to_oci(),
        archive,
    })
}

/// What wrapping one rootfs archive produced.
pub(super) struct WrappedRootfs {
    /// The digest of the generated OCI manifest, which a digest-pinned reference must equal.
    pub(super) manifest_digest: OciDigest,
    /// The SHA-256 of the archive file's own bytes, hashed while they were copied into the
    /// layout, so it names exactly the bytes that are compiled.
    pub(super) archive_digest: OciDigest,
}

/// Builds the layout [`build_oci_layout_from_rootfs_tar`] describes and also reports the digest
/// of the archive bytes it read.
pub(super) fn wrap_rootfs_tar(
    rootfs_tar: &Path,
    out_layout: &Path,
) -> Result<WrappedRootfs, PreparedPublishError> {
    let mut source = open_archive(rootfs_tar)?;
    let blobs = out_layout.join("blobs/sha256");
    fs::create_dir_all(&blobs).map_err(|_| compile_err("failed to create OCI layout blobs dir"))?;
    let temp_layer = blobs.join(".layer.staging");
    let (compressed, layer_digest, layer_size) = stream_layer(&mut source, Some(&temp_layer))?;
    let final_layer = blobs.join(hex_of(&layer_digest));
    fs::rename(&temp_layer, &final_layer)
        .map_err(|_| compile_err("failed to place rootfs layer blob in OCI layout"))?;

    let diff_id = if compressed {
        let staged = File::open(&final_layer);
        hash_gunzip(staged.map_err(|_| compile_err("failed to reopen gzip layer"))?)?
    } else {
        layer_digest.clone()
    };
    let documents = LayoutDocuments::of(compressed, &layer_digest, layer_size, &diff_id)?;
    write_blob(&blobs, &documents.config)?;
    let manifest_digest = write_blob(&blobs, &documents.manifest)?;

    let index_bytes = serde_json::to_vec(&serde_json::json!({
        "schemaVersion": 2,
        "manifests": [{
            "mediaType": MANIFEST_MEDIA_TYPE,
            "digest": manifest_digest.as_str(),
            "size": documents.manifest.len(),
            "platform": { "architecture": "amd64", "os": "linux" },
        }],
    }))
    .map_err(|_| compile_err("failed to encode OCI index"))?;
    write_file(&out_layout.join("index.json"), &index_bytes)?;
    write_file(
        &out_layout.join("oci-layout"),
        br#"{"imageLayoutVersion":"1.0.0"}"#,
    )?;
    Ok(WrappedRootfs {
        manifest_digest,
        archive_digest: layer_digest,
    })
}

/// The image configuration and manifest generated around one archive. Both are settled by the
/// archive bytes, so the layout written and the digests reported without one always agree.
struct LayoutDocuments {
    config: Vec<u8>,
    manifest: Vec<u8>,
}

impl LayoutDocuments {
    fn of(
        compressed: bool,
        layer_digest: &OciDigest,
        layer_size: u64,
        diff_id: &OciDigest,
    ) -> Result<Self, PreparedPublishError> {
        let config = serde_json::to_vec(&serde_json::json!({
            "architecture": "amd64",
            "os": "linux",
            "rootfs": { "type": "layers", "diff_ids": [diff_id.as_str()] },
            "config": {},
        }))
        .map_err(|_| compile_err("failed to encode OCI config"))?;
        let config_digest = Sha256Digest::of(&config).to_oci();
        let manifest = serde_json::to_vec(&serde_json::json!({
            "schemaVersion": 2,
            "mediaType": MANIFEST_MEDIA_TYPE,
            "config": {
                "mediaType": CONFIG_MEDIA_TYPE,
                "digest": config_digest.as_str(),
                "size": config.len(),
            },
            "layers": [{
                "mediaType": if compressed { GZIP_TAR_MEDIA_TYPE } else { TAR_MEDIA_TYPE },
                "digest": layer_digest.as_str(),
                "size": layer_size,
            }],
        }))
        .map_err(|_| compile_err("failed to encode OCI manifest"))?;
        Ok(Self { config, manifest })
    }
}

/// Hashes the archive, copying its bytes to `destination` when there is one.
fn stream_layer(
    reader: &mut File,
    destination: Option<&Path>,
) -> Result<(bool, OciDigest, u64), PreparedPublishError> {
    let mut out = destination
        .map(|destination| {
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(destination)
                .map_err(|_| compile_err("failed to create staged layer file"))
        })
        .transpose()?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0_u8; 64 * 1024];
    let mut total = 0_u64;
    let mut first_two = [0_u8; 2];
    let mut first_len = 0_usize;
    loop {
        let count = reader
            .read(&mut buffer)
            .map_err(|_| compile_err("failed to read rootfs tar"))?;
        if count == 0 {
            break;
        }
        if first_len < 2 {
            let take = (2 - first_len).min(count);
            first_two[first_len..first_len + take].copy_from_slice(&buffer[..take]);
            first_len += take;
        }
        total = total
            .checked_add(u64::try_from(count).unwrap_or(u64::MAX))
            .filter(|size| *size <= MAX_ROOTFS_ARCHIVE_BYTES)
            .ok_or_else(|| verify_err("rootfs tar archive exceeded size bound"))?;
        hasher.update(&buffer[..count]);
        if let Some(out) = out.as_mut() {
            out.write_all(&buffer[..count])
                .map_err(|_| compile_err("failed to write staged layer file"))?;
        }
    }
    let compressed = first_len == 2 && first_two == [0x1f, 0x8b];
    Ok((compressed, finish_digest(hasher), total))
}

fn hash_gunzip(file: File) -> Result<OciDigest, PreparedPublishError> {
    // The importer and the normalizer decode every gzip member, so the diff_id must cover them all.
    let mut decoder = MultiGzDecoder::new(file);
    let mut hasher = Sha256::new();
    let mut buffer = vec![0_u8; 64 * 1024];
    let mut total = 0_u64;
    loop {
        let count = decoder
            .read(&mut buffer)
            .map_err(|_| compile_err("rootfs tar.gz failed gzip decompression"))?;
        if count == 0 {
            break;
        }
        total = total
            .checked_add(u64::try_from(count).unwrap_or(u64::MAX))
            .filter(|size| *size <= MAX_ROOTFS_ARCHIVE_BYTES)
            .ok_or_else(|| verify_err("decompressed rootfs tar exceeded size bound"))?;
        hasher.update(&buffer[..count]);
    }
    Ok(finish_digest(hasher))
}

fn write_blob(blobs: &Path, bytes: &[u8]) -> Result<OciDigest, PreparedPublishError> {
    let digest = Sha256Digest::of(bytes).to_oci();
    write_file(&blobs.join(hex_of(&digest)), bytes)?;
    Ok(digest)
}

fn write_file(path: &Path, bytes: &[u8]) -> Result<(), PreparedPublishError> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|_| compile_err("failed to create OCI layout file"))?;
    file.write_all(bytes)
        .map_err(|_| compile_err("failed to write OCI layout file"))
}

fn finish_digest(hasher: Sha256) -> OciDigest {
    let mut bytes = [0_u8; 32];
    bytes.copy_from_slice(hasher.finalize().as_ref());
    Sha256Digest::from_bytes(bytes).to_oci()
}

fn hex_of(digest: &OciDigest) -> &str {
    digest
        .as_str()
        .strip_prefix("sha256:")
        .expect("canonical sha256 digest")
}

fn compile_err(detail: &str) -> PreparedPublishError {
    PreparedPublishError::new(PreparedPublishErrorKind::CompileFailed, detail)
}
