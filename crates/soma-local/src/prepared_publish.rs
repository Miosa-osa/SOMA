//! Publishing verified or locally compiled Generations into a host's prepared store.
//!
//! The request shape and its validation live here so every target validates inputs identically,
//! while KVM prepared-store execution and cache refresh live behind the Linux `x86_64` backend.

#[cfg(test)]
mod tests;
mod validate;

use serde::Deserialize;
use soma::GenerationId;

use crate::PreparedSummary;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub(crate) use validate::decode_base64;
use validate::validate_reference;

/// One request to verify and publish (or locally compile, certify, and publish) a prepared
/// Generation into `SOMA_GENERATION_STORE`.
#[derive(Clone, Debug, Default, Eq, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PublishPreparedRequest {
    /// Image reference this prepared Generation answers to.
    pub reference: String,
    /// Optional expected canonical `GenerationId` (`sha256:<64-hex>`).
    #[serde(default)]
    pub generation_id: Option<String>,
    /// Host path to a staged certified Generation directory (`generation.id` and `store/`).
    #[serde(default)]
    pub bundle_path: Option<String>,
    /// Host path to a `.tar` or `.tar.gz` certified Generation archive.
    #[serde(default)]
    pub bundle_archive_path: Option<String>,
    /// Base64-encoded `.tar` or `.tar.gz` certified Generation archive for inline HTTP ingest.
    #[serde(default)]
    pub bundle_archive_base64: Option<String>,
    /// Host path to an OCI 1.1 layout directory to compile and certify locally.
    #[serde(default)]
    pub oci_layout_path: Option<String>,
    /// Host path to a custom rootfs `.tar` or `.tar.gz` archive to compile and certify locally.
    #[serde(default)]
    pub rootfs_tar_path: Option<String>,
    /// The `sha256:<64-hex>` digest the caller expects of the `rootfs_tar_path` file's bytes.
    #[serde(default)]
    pub rootfs_tar_sha256: Option<String>,
    /// Answers the entry that already claims `reference` instead of compiling a second one.
    #[serde(default)]
    pub reuse_existing: bool,
    /// Requested vCPU count for local compilation (`oci_layout_path` or `rootfs_tar_path`).
    #[serde(default)]
    pub vcpus: Option<u16>,
    /// Requested boot memory in MiB for local compilation.
    #[serde(default)]
    pub memory_mib: Option<u64>,
    /// Requested live-resize memory ceiling in MiB for local compilation.
    #[serde(default)]
    pub ceiling_mib: Option<u64>,
    /// Requested writable disk size in MiB for local compilation.
    #[serde(default)]
    pub disk_mib: Option<u64>,
    /// Explicit compiler policy version for local compilation.
    #[serde(default)]
    pub compiler_policy: Option<u16>,
    /// Maximum instance lifetime in seconds for local compilation.
    #[serde(default)]
    pub ttl_seconds: Option<u64>,
}

impl PublishPreparedRequest {
    /// Validates the reference, source selection, optional `generation_id`, and shape bounds.
    ///
    /// # Errors
    ///
    /// Returns [`PublishPreparedError::InvalidReference`] or
    /// [`PublishPreparedError::InvalidSource`] for any malformed or conflicting input.
    pub fn validate(&self) -> Result<(), PublishPreparedError> {
        validate_reference(&self.reference)?;
        if let Some(id) = self.generation_id.as_deref() {
            GenerationId::new(id.to_owned()).map_err(|_| {
                PublishPreparedError::InvalidSource(
                    "generation_id must be sha256:<64 lowercase hex digits>".to_owned(),
                )
            })?;
        }
        let sources = [
            self.bundle_path.as_deref(),
            self.bundle_archive_path.as_deref(),
            self.bundle_archive_base64.as_deref(),
            self.oci_layout_path.as_deref(),
            self.rootfs_tar_path.as_deref(),
        ];
        let present = sources.iter().filter(|source| source.is_some()).count();
        if present != 1 {
            return Err(PublishPreparedError::InvalidSource(
                "exactly one of bundle_path, bundle_archive_path, bundle_archive_base64, \
                 oci_layout_path, or rootfs_tar_path must be specified"
                    .to_owned(),
            ));
        }
        for path in [
            self.bundle_path.as_deref(),
            self.bundle_archive_path.as_deref(),
            self.oci_layout_path.as_deref(),
            self.rootfs_tar_path.as_deref(),
        ]
        .into_iter()
        .flatten()
        {
            if path.is_empty() || path.contains('\0') {
                return Err(PublishPreparedError::InvalidSource(
                    "source path must be non-empty and contain no NUL bytes".to_owned(),
                ));
            }
        }
        if let Some(encoded) = self.bundle_archive_base64.as_deref() {
            let decoded = validate::decode_base64(encoded)?;
            if decoded.is_empty() {
                return Err(PublishPreparedError::InvalidSource(
                    "bundle_archive_base64 must not decode to empty bytes".to_owned(),
                ));
            }
        }
        let is_compile = self.oci_layout_path.is_some() || self.rootfs_tar_path.is_some();
        validate::validate_compile_options(self, is_compile)?;
        let has_shape = self.vcpus.is_some()
            || self.memory_mib.is_some()
            || self.ceiling_mib.is_some()
            || self.disk_mib.is_some()
            || self.compiler_policy.is_some()
            || self.ttl_seconds.is_some();
        if !is_compile && has_shape {
            return Err(PublishPreparedError::InvalidSource(
                "shape fields apply only to oci_layout_path or rootfs_tar_path compilation"
                    .to_owned(),
            ));
        }
        if is_compile {
            validate_compile_shape(self)?;
        }
        Ok(())
    }
}

fn validate_compile_shape(request: &PublishPreparedRequest) -> Result<(), PublishPreparedError> {
    if request.vcpus == Some(0) {
        return Err(PublishPreparedError::InvalidSource(
            "vcpus must be at least 1".to_owned(),
        ));
    }
    let memory = request.memory_mib.unwrap_or(1024);
    if memory < 128 {
        return Err(PublishPreparedError::InvalidSource(
            "memory_mib must be at least 128".to_owned(),
        ));
    }
    if let Some(ceiling) = request.ceiling_mib
        && ceiling <= memory
    {
        return Err(PublishPreparedError::InvalidSource(
            "ceiling_mib must exceed memory_mib".to_owned(),
        ));
    }
    if request.ttl_seconds == Some(0) {
        return Err(PublishPreparedError::InvalidSource(
            "ttl_seconds must be positive".to_owned(),
        ));
    }
    Ok(())
}

/// The admitted prepared entry returned after verification and atomic publication.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PublishPreparedOutcome {
    /// Summary matching `GET /v1/prepared` for the newly admitted entry.
    pub summary: PreparedSummary,
    /// `true` when this call installed a new entry, `false` on an idempotent repeat.
    pub created: bool,
}

/// Why a prepared Generation could not be published.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PublishPreparedError {
    /// This host has no `SOMA_GENERATION_STORE` configured or is a non-KVM target.
    Unsupported,
    /// `SOMA_GENERATION_STORE` cannot be read, locked, or updated.
    StoreUnavailable(String),
    /// The requested image reference violates prepared reference validation.
    InvalidReference(String),
    /// The request source, base64 encoding, `generation_id`, or compile shape is invalid.
    InvalidSource(String),
    /// Symlink, digest, manifest, EROFS, ext4, or snapshot verification failed.
    VerificationFailed(String),
    /// The reference is already claimed by a different Generation.
    ReferenceConflict {
        reference: String,
        existing_generation_id: String,
        requested_generation_id: String,
    },
    /// Multiple entries in the prepared store already claim this reference.
    AmbiguousReference(String),
    /// Local compilation or certification tools are not configured on this host.
    CompilerUnavailable(String),
    /// Local compilation or snapshot certification failed.
    CompileFailed(String),
}

impl PublishPreparedError {
    /// The stable machine-readable error code reported by `soma-api`.
    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self {
            Self::Unsupported => "prepared_store_unavailable",
            Self::StoreUnavailable(_) => "prepared_store_unreadable",
            Self::InvalidReference(_) => "invalid_reference",
            Self::InvalidSource(_) => "invalid_source",
            Self::VerificationFailed(_) => "verification_failed",
            Self::ReferenceConflict { .. } => "reference_conflict",
            Self::AmbiguousReference(_) => "ambiguous_reference",
            Self::CompilerUnavailable(_) => "compiler_unavailable",
            Self::CompileFailed(_) => "compile_failed",
        }
    }
}

/// Verifies and atomically publishes (or locally compiles, certifies, and publishes) one
/// Generation into this host's `SOMA_GENERATION_STORE`, refreshing the in-process prepared cache.
///
/// # Errors
///
/// Returns the first input validation, verification, conflict, store, or compilation refusal.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub fn publish_prepared_generation(
    request: &PublishPreparedRequest,
) -> Result<PublishPreparedOutcome, PublishPreparedError> {
    request.validate()?;
    crate::backend::publish_prepared_generation(request)
}

/// Non-KVM targets have no prepared store.
///
/// # Errors
///
/// Returns the request's own validation refusal first, and otherwise
/// [`PublishPreparedError::Unsupported`].
#[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
pub fn publish_prepared_generation(
    request: &PublishPreparedRequest,
) -> Result<PublishPreparedOutcome, PublishPreparedError> {
    request.validate()?;
    Err(PublishPreparedError::Unsupported)
}
