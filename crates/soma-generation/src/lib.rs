#![doc = "Verified OCI input, normalized rootfs, and Generation compiler artifacts for SOMA."]
#![deny(unsafe_code)]

mod digest;
mod error;
mod generation;
mod import;
mod layer_tar;
mod layout;
mod layout_image;
mod manifest;
mod normalize;
mod oci;
mod publish;
mod root;
mod store;
mod tar_preflight;
/// External inputs for Template resolution and the projection of a Lock onto the compiler.
pub mod template_inputs;
mod traversal;
mod types;
mod verify;

pub use error::{ImportError, ImportErrorKind, ImportPhase};
pub use generation::{
    ArtifactDescriptor, ArtifactRole, BoundTool, BuildHost, BuilderEnvironment, CandidateId,
    Certification, CompileError, CompileErrorKind, CompileGeneration, CompilePhase,
    CompiledCandidate, CompiledPreparedCandidate, CompilerProfile, ContractBinding,
    DEFAULT_HOTPLUG_BYTES, ErofsEvidence, GenerationManifest, HOTPLUG_BLOCK_BYTES, Incompatibility,
    InitramfsContents, InstalledGeneration, LifetimeLimits, MAX_PREPARED_REFERENCE_BYTES,
    MachineInputs, OverlayEvidence, PreparedBundleSource, PreparedCompileHost,
    PreparedCompileInput, PreparedCompileRequest, PreparedCompileShape, PreparedPublishError,
    PreparedPublishErrorKind, PreparedPublishOutcome, ProfileLimits, PublishedCandidate,
    PublishedGeneration, Sha256Digest, SnapshotBinding, SnapshotSource, StartupBehavior,
    TemplateImage, TemplateRevision, ToolOutcome, Toolchain, TreeBounds, ValidatedReference,
    VerifiedCandidate, VerifiedGeneration, VerifiedKernel, VerifiedKernelConfig,
    admit_installed_generation, admit_verified_handoff, build_oci_layout_from_rootfs_tar, certify,
    certify_candidate, compile_generation, compile_prepared_candidate, contracts,
    declared_policy_version, derive_generation_id, entry_name_for_reference, erofs, initramfs,
    install_snapshot, installed_policy_version, kernel, kernel_config,
    manifest as generation_manifest, open_artifact, overlay, prepared, promote_candidate,
    publish_prepared_bundle, select_compiler_profile, template, toolchain,
    validate_prepared_reference, verify_candidate, verify_generation, verify_kernel_config,
    verify_kernel_config_for,
};
pub use import::import_oci_layout;
pub use layout_image::{LayoutImage, resolve_layout_image};
pub use normalize::{
    NormalizeError, NormalizeErrorKind, NormalizeOciRootfs, NormalizePhase, NormalizedRootfs,
    RootfsLimits, normalize_oci_rootfs,
};
pub use template_inputs::{
    LayoutResolver, LockProjectionError, RootfsOracle, compiler_revision, profile_v1_backend,
    profile_v2_backend,
};
pub use types::{ImportLimits, ImportOciLayout, ImportedOci, OciSelection};
