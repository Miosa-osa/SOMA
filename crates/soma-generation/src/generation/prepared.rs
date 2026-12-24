//! Atomic staging, verification, compilation, and publication of prepared Generations.
//!
//! A prepared store holds one immutable directory per Generation beside a private `.incoming`
//! staging root. Every publish stages into `.incoming`, refuses any symbolic link or special file,
//! independently re-verifies the Generation and every artifact it names from bytes on disk,
//! synchronizes files and directories, and commits into the prepared root with no-replace
//! semantics under an exclusive lock.

mod archive;
mod commit;
mod compile;
mod incoming;
mod ingest;
mod reference;
mod rootfs_layout;
mod shape;
mod stage;
mod staged_write;
mod tree;

use std::{
    error::Error,
    fmt,
    path::{Path, PathBuf},
};

use soma::{GenerationId, OciDigest};

use super::manifest::GenerationManifest;

pub use compile::{
    CompiledPreparedCandidate, PreparedCompileHost, PreparedCompileInput, PreparedCompileRequest,
    compile_prepared_candidate,
};
pub use reference::{
    MAX_PREPARED_REFERENCE_BYTES, ValidatedReference, entry_name_for_reference,
    validate_prepared_reference,
};
pub use rootfs_layout::{RootfsTarDigests, build_oci_layout_from_rootfs_tar, rootfs_tar_digests};
pub use shape::{PreparedCompileShape, select_compiler_profile};
pub use stage::publish_prepared_bundle;

/// Where a prepared Generation bundle is read from before staging and verification.
#[derive(Clone, Debug)]
pub enum PreparedBundleSource<'a> {
    /// An existing directory on disk holding `generation.id` and `store/`.
    Directory(&'a Path),
    /// A `.tar` or `.tar.gz` archive file on disk holding `generation.id` and `store/`.
    ArchiveFile(&'a Path),
    /// In-memory `.tar` or `.tar.gz` archive bytes holding `generation.id` and `store/`.
    ArchiveBytes(&'a [u8]),
}

/// The result of publishing one verified Generation into a prepared store.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PreparedPublishOutcome {
    /// The validated image reference this entry answers to.
    pub reference: String,
    /// The verified ready Generation identity.
    pub generation_id: GenerationId,
    /// The verified ready Generation manifest.
    pub manifest: GenerationManifest,
    /// The final immutable directory inside the prepared store.
    pub entry_path: PathBuf,
    /// `true` when this call installed a new entry, `false` on an idempotent match.
    pub created: bool,
}

/// Classification of a prepared-Generation publication or compilation refusal.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PreparedPublishErrorKind {
    /// The supplied image reference violates the prepared reference grammar.
    InvalidReference,
    /// The supplied request source or machine shape is malformed or unsupported.
    InvalidSource,
    /// Cryptographic, format, symlink, or manifest verification rejected the staged bundle.
    VerificationFailed,
    /// Another Generation already claims this reference in the prepared store.
    ReferenceConflict,
    /// Multiple existing entries already claim this reference in the prepared store.
    AmbiguousReference,
    /// The prepared store root is missing, linked, or cannot be accessed.
    StoreUnavailable,
    /// Compilation of the supplied OCI layout or rootfs archive failed.
    CompileFailed,
}

/// A typed refusal returned while compiling, verifying, or publishing a prepared Generation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PreparedPublishError {
    kind: PreparedPublishErrorKind,
    detail: String,
    existing_generation_id: Option<GenerationId>,
    requested_generation_id: Option<GenerationId>,
}

impl PreparedPublishError {
    pub(crate) fn new(kind: PreparedPublishErrorKind, detail: impl Into<String>) -> Self {
        Self {
            kind,
            detail: detail.into(),
            existing_generation_id: None,
            requested_generation_id: None,
        }
    }

    pub(crate) fn conflict(existing: GenerationId, requested: GenerationId) -> Self {
        let detail = format!(
            "reference already claims {} rather than {}",
            existing.as_str(),
            requested.as_str()
        );
        Self {
            kind: PreparedPublishErrorKind::ReferenceConflict,
            detail,
            existing_generation_id: Some(existing),
            requested_generation_id: Some(requested),
        }
    }

    /// Returns the error classification.
    #[must_use]
    pub const fn kind(&self) -> PreparedPublishErrorKind {
        self.kind
    }

    /// Returns the human-readable refusal reason.
    #[must_use]
    pub fn detail(&self) -> &str {
        &self.detail
    }

    /// Returns the existing `GenerationId` when [`Self::kind`] is
    /// [`PreparedPublishErrorKind::ReferenceConflict`].
    #[must_use]
    pub const fn existing_generation_id(&self) -> Option<&GenerationId> {
        self.existing_generation_id.as_ref()
    }

    /// Returns the requested `GenerationId` when [`Self::kind`] is
    /// [`PreparedPublishErrorKind::ReferenceConflict`].
    #[must_use]
    pub const fn requested_generation_id(&self) -> Option<&GenerationId> {
        self.requested_generation_id.as_ref()
    }
}

impl fmt::Display for PreparedPublishError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.detail)
    }
}

impl Error for PreparedPublishError {}

/// Checks that a digest-pinned reference matches the OCI manifest digest certified into a manifest.
pub(crate) fn verify_pinned_digest(
    reference: &ValidatedReference,
    oci_manifest_digest: &OciDigest,
) -> Result<(), PreparedPublishError> {
    if let Some(pinned) = reference.pinned_digest()
        && pinned != oci_manifest_digest
    {
        return Err(PreparedPublishError::new(
            PreparedPublishErrorKind::VerificationFailed,
            "the Generation OCI manifest digest does not match the pinned reference digest",
        ));
    }
    Ok(())
}
