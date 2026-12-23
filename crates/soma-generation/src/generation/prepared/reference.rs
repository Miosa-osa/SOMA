//! Strict prepared-store image reference validation and deterministic entry naming.

use soma::{OciDigest, OciImage};

use super::{PreparedPublishError, PreparedPublishErrorKind};
use crate::generation::artifacts::Sha256Digest;

/// Maximum accepted length of a prepared image reference, matching [`soma::OciImage`].
pub const MAX_PREPARED_REFERENCE_BYTES: usize = 1_024;

/// One strictly validated prepared-store image reference.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ValidatedReference {
    raw: String,
    pinned_digest: Option<OciDigest>,
}

impl ValidatedReference {
    /// Returns the exact validated reference text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.raw
    }

    /// Returns the pinned `@sha256:...` digest when the reference carries one.
    #[must_use]
    pub const fn pinned_digest(&self) -> Option<&OciDigest> {
        self.pinned_digest.as_ref()
    }
}

/// Validates a prepared Generation image reference.
///
/// Refuses empty or oversized strings, whitespace, NUL or control bytes, backslashes, path
/// traversal segments (`.` or `..`), leading or trailing `/`, malformed tags, and malformed
/// `@sha256:...` pins.
///
/// # Errors
///
/// Returns [`PreparedPublishErrorKind::InvalidReference`] for any malformed reference.
pub fn validate_prepared_reference(
    reference: &str,
) -> Result<ValidatedReference, PreparedPublishError> {
    if reference.is_empty()
        || reference.len() > MAX_PREPARED_REFERENCE_BYTES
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
    let (name_and_tag, pinned_digest) = match reference.rsplit_once('@') {
        Some((repo, digest)) => {
            if repo.is_empty() || repo.contains('@') {
                return Err(invalid_ref(
                    "digest-pinned reference has an invalid repository prefix",
                ));
            }
            let digest = OciDigest::parse(digest)
                .map_err(|_| invalid_ref("digest pin must be sha256:<64 lowercase hex digits>"))?;
            (repo, Some(digest))
        }
        None => (reference, None),
    };
    validate_name_and_tag(name_and_tag)?;
    Ok(ValidatedReference {
        raw: reference.to_owned(),
        pinned_digest,
    })
}

fn validate_name_and_tag(name_and_tag: &str) -> Result<(), PreparedPublishError> {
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

/// Computes the deterministic, path-safe prepared-store directory name for one reference.
#[must_use]
pub fn entry_name_for_reference(reference: &ValidatedReference) -> String {
    let digest = Sha256Digest::of(reference.as_str().as_bytes()).to_string();
    let hex = digest.strip_prefix("sha256:").unwrap_or(&digest);
    format!("ref-{hex}")
}

/// Whether `name` has the exact form [`entry_name_for_reference`] gives a published entry.
pub(super) fn is_published_entry_name(name: &str) -> bool {
    name.strip_prefix("ref-").is_some_and(is_canonical_hex)
}

/// Whether `text` is one SHA-256 digest in canonical lowercase hexadecimal.
pub(super) fn is_canonical_hex(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn invalid_ref(detail: &str) -> PreparedPublishError {
    PreparedPublishError::new(PreparedPublishErrorKind::InvalidReference, detail)
}
