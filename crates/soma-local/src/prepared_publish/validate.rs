//! Portable validation for prepared-Generation references and inline base64 archives.

use soma::{OciDigest, OciImage};

use super::PublishPreparedError;

/// Maximum length of a prepared image reference, matching `soma::OciImage`.
const MAX_REFERENCE_BYTES: usize = 1_024;

pub(super) fn validate_reference(reference: &str) -> Result<(), PublishPreparedError> {
    if reference.is_empty()
        || reference.len() > MAX_REFERENCE_BYTES
        || reference
            .bytes()
            .any(|b| b.is_ascii_control() || b == b'\\')
        || reference.contains(char::is_whitespace)
        || OciImage::parse(reference).is_err()
    {
        return Err(invalid_ref(
            "reference is empty, oversized, or contains forbidden characters",
        ));
    }
    if !reference
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'/' | b'@' | b'-'))
    {
        return Err(invalid_ref("reference contains unsupported characters"));
    }
    let name_and_tag = match reference.rsplit_once('@') {
        Some((repo, digest)) => {
            if repo.is_empty() || repo.contains('@') {
                return Err(invalid_ref(
                    "digest-pinned reference has an invalid repository prefix",
                ));
            }
            OciDigest::parse(digest)
                .map_err(|_| invalid_ref("digest pin must be sha256:<64 lowercase hex digits>"))?;
            repo
        }
        None => reference,
    };
    if name_and_tag.starts_with('/') || name_and_tag.ends_with('/') {
        return Err(invalid_ref("reference must not start or end with '/'"));
    }
    let (repository, tag) = match name_and_tag.rsplit_once(':') {
        Some((repo, tag)) if !tag.contains('/') => {
            if repo.is_empty() || tag.is_empty() || tag == "." || tag == ".." {
                return Err(invalid_ref("reference tag is empty or invalid"));
            }
            (repo, Some(tag))
        }
        _ => (name_and_tag, None),
    };
    for segment in repository.split('/') {
        if segment.is_empty()
            || segment == "."
            || segment == ".."
            || !segment
                .bytes()
                .next()
                .is_some_and(|b| b.is_ascii_alphanumeric())
        {
            return Err(invalid_ref(
                "reference repository contains an invalid path segment",
            ));
        }
    }
    if let Some(tag) = tag
        && !tag
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        return Err(invalid_ref(
            "reference tag must start with an alphanumeric or underscore",
        ));
    }
    Ok(())
}

/// Refuses the two compile-only options on a request that compiles nothing or has no archive.
pub(super) fn validate_compile_options(
    request: &super::PublishPreparedRequest,
    is_compile: bool,
) -> Result<(), PublishPreparedError> {
    if request.reuse_existing && !is_compile {
        return Err(PublishPreparedError::InvalidSource(
            "reuse_existing applies only to oci_layout_path or rootfs_tar_path compilation"
                .to_owned(),
        ));
    }
    let Some(digest) = request.rootfs_tar_sha256.as_deref() else {
        return Ok(());
    };
    if request.rootfs_tar_path.is_none() {
        return Err(PublishPreparedError::InvalidSource(
            "rootfs_tar_sha256 applies only to rootfs_tar_path".to_owned(),
        ));
    }
    OciDigest::parse(digest).map(drop).map_err(|_| {
        PublishPreparedError::InvalidSource(
            "rootfs_tar_sha256 must be sha256:<64 lowercase hex digits>".to_owned(),
        )
    })
}

/// Decodes standard RFC 4648 base64 strictly (no whitespace, valid padding).
pub(crate) fn decode_base64(input: &str) -> Result<Vec<u8>, PublishPreparedError> {
    let bytes = input.as_bytes();
    if bytes.is_empty() || !bytes.len().is_multiple_of(4) {
        return Err(PublishPreparedError::InvalidSource(
            "bundle_archive_base64 must be non-empty padded standard base64".to_owned(),
        ));
    }
    let mut out = Vec::with_capacity((bytes.len() / 4) * 3);
    for (chunk_idx, chunk) in bytes.as_chunks::<4>().0.iter().enumerate() {
        let is_last = (chunk_idx + 1) * 4 == bytes.len();
        let a = b64_val(chunk[0])?;
        let b = b64_val(chunk[1])?;
        if chunk[2] == b'=' {
            if !is_last || chunk[3] != b'=' || (b & 0x0f) != 0 {
                return Err(invalid_b64());
            }
            out.push((a << 2) | (b >> 4));
            continue;
        }
        let c = b64_val(chunk[2])?;
        if chunk[3] == b'=' {
            if !is_last || (c & 0x03) != 0 {
                return Err(invalid_b64());
            }
            out.push((a << 2) | (b >> 4));
            out.push((b << 4) | (c >> 2));
            continue;
        }
        let d = b64_val(chunk[3])?;
        out.push((a << 2) | (b >> 4));
        out.push((b << 4) | (c >> 2));
        out.push((c << 6) | d);
    }
    Ok(out)
}

fn b64_val(byte: u8) -> Result<u8, PublishPreparedError> {
    match byte {
        b'A'..=b'Z' => Ok(byte - b'A'),
        b'a'..=b'z' => Ok(byte - b'a' + 26),
        b'0'..=b'9' => Ok(byte - b'0' + 52),
        b'+' => Ok(62),
        b'/' => Ok(63),
        _ => Err(invalid_b64()),
    }
}

fn invalid_ref(detail: &str) -> PublishPreparedError {
    PublishPreparedError::InvalidReference(detail.to_owned())
}

fn invalid_b64() -> PublishPreparedError {
    PublishPreparedError::InvalidSource(
        "bundle_archive_base64 is not valid canonical base64".to_owned(),
    )
}
