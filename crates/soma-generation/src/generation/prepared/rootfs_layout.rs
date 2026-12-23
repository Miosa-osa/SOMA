//! Wraps one custom rootfs `.tar` or `.tar.gz` archive into a content-addressed OCI layout so it
//! passes through SOMA's full OCI import and hostile rootfs normalization pipeline.

use std::{
    fs::{self, File, OpenOptions},
    io::{Read as _, Write as _},
    path::Path,
};

use flate2::read::MultiGzDecoder;
use sha2::{Digest as _, Sha256};
use soma::OciDigest;

use super::{PreparedPublishError, PreparedPublishErrorKind, tree::verify_err};
use crate::generation::artifacts::Sha256Digest;

const MAX_ROOTFS_ARCHIVE_BYTES: u64 = 16 * 1024 * 1024 * 1024;
const TAR_MEDIA_TYPE: &str = "application/vnd.oci.image.layer.v1.tar";
const GZIP_TAR_MEDIA_TYPE: &str = "application/vnd.oci.image.layer.v1.tar+gzip";
const CONFIG_MEDIA_TYPE: &str = "application/vnd.oci.image.config.v1+json";
const MANIFEST_MEDIA_TYPE: &str = "application/vnd.oci.image.manifest.v1+json";

/// Builds a single-layer `linux/amd64` OCI 1.1 image layout in `out_layout` from one custom
/// rootfs `.tar` or `.tar.gz` archive file, returning the resulting OCI manifest digest.
///
/// The source path must be a regular non-symlink file. The layer bytes are streamed directly into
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
    let meta = fs::symlink_metadata(rootfs_tar).map_err(|_| {
        PreparedPublishError::new(
            PreparedPublishErrorKind::InvalidSource,
            "rootfs tar archive does not exist or cannot be described",
        )
    })?;
    if meta.file_type().is_symlink() {
        return Err(verify_err("rootfs tar path must not be a symbolic link"));
    }
    if !meta.is_file() {
        return Err(PreparedPublishError::new(
            PreparedPublishErrorKind::InvalidSource,
            "rootfs tar path is not a regular file",
        ));
    }
    if meta.len() == 0 || meta.len() > MAX_ROOTFS_ARCHIVE_BYTES {
        return Err(PreparedPublishError::new(
            PreparedPublishErrorKind::InvalidSource,
            "rootfs tar archive is empty or exceeds the supported size bound",
        ));
    }

    let blobs = out_layout.join("blobs/sha256");
    fs::create_dir_all(&blobs).map_err(|_| compile_err("failed to create OCI layout blobs dir"))?;
    let temp_layer = blobs.join(".layer.staging");
    let (compressed, layer_digest, layer_size) = stream_layer(rootfs_tar, &temp_layer)?;
    let layer_hex = hex_of(&layer_digest);
    let final_layer = blobs.join(layer_hex);
    fs::rename(&temp_layer, &final_layer)
        .map_err(|_| compile_err("failed to place rootfs layer blob in OCI layout"))?;

    let diff_id = if compressed {
        hash_gunzip(&final_layer)?
    } else {
        layer_digest.clone()
    };
    let layer_media_type = if compressed {
        GZIP_TAR_MEDIA_TYPE
    } else {
        TAR_MEDIA_TYPE
    };

    let config_bytes = serde_json::to_vec(&serde_json::json!({
        "architecture": "amd64",
        "os": "linux",
        "rootfs": {
            "type": "layers",
            "diff_ids": [diff_id.as_str()],
        },
        "config": {},
    }))
    .map_err(|_| compile_err("failed to encode OCI config"))?;
    let config_digest = write_blob(&blobs, &config_bytes)?;

    let manifest_bytes = serde_json::to_vec(&serde_json::json!({
        "schemaVersion": 2,
        "mediaType": MANIFEST_MEDIA_TYPE,
        "config": {
            "mediaType": CONFIG_MEDIA_TYPE,
            "digest": config_digest.as_str(),
            "size": config_bytes.len(),
        },
        "layers": [{
            "mediaType": layer_media_type,
            "digest": layer_digest.as_str(),
            "size": layer_size,
        }],
    }))
    .map_err(|_| compile_err("failed to encode OCI manifest"))?;
    let manifest_digest = write_blob(&blobs, &manifest_bytes)?;

    let index_bytes = serde_json::to_vec(&serde_json::json!({
        "schemaVersion": 2,
        "manifests": [{
            "mediaType": MANIFEST_MEDIA_TYPE,
            "digest": manifest_digest.as_str(),
            "size": manifest_bytes.len(),
            "platform": {
                "architecture": "amd64",
                "os": "linux",
            },
        }],
    }))
    .map_err(|_| compile_err("failed to encode OCI index"))?;
    write_file(&out_layout.join("index.json"), &index_bytes)?;
    write_file(
        &out_layout.join("oci-layout"),
        br#"{"imageLayoutVersion":"1.0.0"}"#,
    )?;
    Ok(manifest_digest)
}

fn stream_layer(
    source: &Path,
    destination: &Path,
) -> Result<(bool, OciDigest, u64), PreparedPublishError> {
    let mut reader = File::open(source).map_err(|_| compile_err("failed to open rootfs tar"))?;
    let mut out = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(destination)
        .map_err(|_| compile_err("failed to create staged layer file"))?;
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
        out.write_all(&buffer[..count])
            .map_err(|_| compile_err("failed to write staged layer file"))?;
    }
    let compressed = first_len == 2 && first_two == [0x1f, 0x8b];
    Ok((compressed, finish_digest(hasher), total))
}

fn hash_gunzip(path: &Path) -> Result<OciDigest, PreparedPublishError> {
    let file = File::open(path).map_err(|_| compile_err("failed to reopen gzip layer"))?;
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
