#![doc = "Durable local state and target-gated host adapters for SOMA."]
#![forbid(unsafe_code)]

mod backend;
pub mod capacity;
mod checkpoint;
mod config;
mod egress;
mod error;
mod extra_volume;
mod file_store;
#[cfg_attr(
    not(all(target_os = "linux", target_arch = "x86_64")),
    allow(dead_code)
)]
mod file_wire;
pub mod interrupt;
mod pause;
mod prepared_catalog;
mod prepared_publish;
mod prewarm;
mod prune;
mod resize;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[doc(hidden)]
pub use backend::{CapturedIn, capture_place, capture_source};
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub use backend::{CheckpointArtifact, CheckpointExport, ImportRefusal, ImportStage};
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub use checkpoint::ColdWorkspaceTarget;
pub use checkpoint::{
    CheckpointFailure, CheckpointLimits, CheckpointReceipt, CheckpointVolumeReceipt, CheckpointsOf,
    KeptCheckpoint, TenantCheckpointFailure,
};
pub use pause::{PauseFailure, ResumeFailure};
mod runtime;
mod suspension;
mod tunnel;

#[cfg(test)]
mod test_support;

pub use backend::{BackendProbe, BackendSelection, MachineHosting, machine_hosting, probe_backend};
pub use egress::{EgressSetFailure, EgressSetOutcome, EgressSetRequest, MAX_EGRESS_WINDOW};
pub use extra_volume::{
    EXTRA_VOLUME_MOUNT_PREFIX, ExtraVolumeFailure, ExtraVolumeSuccess, MAX_EXTRA_VOLUMES,
    data_volume_device, data_volume_mount_point,
};
pub use prepared_catalog::{CatalogError, PreparedSummary, prepared_catalog};
pub use prepared_publish::{
    PublishPreparedError, PublishPreparedOutcome, PublishPreparedRequest,
    publish_prepared_generation,
};
pub use prewarm::{
    MAX_TARGET_COUNT, MAX_TARGETS, PrewarmError, PrewarmStatus, PrewarmTarget, Source,
    TargetStatus, UncoveredDemand,
};
pub use prune::{
    InstanceHolds, MAX_KEEP, Pin, PinSource, PruneError, PrunePlan, PruneReason, PruneRequest,
    PrunedEntry, pin_launch_reference,
};
pub use resize::{
    CpuResize, DimensionState, MemoryResize, ResizeFailure, ResizeOutcome, ResizeRequest, Resizer,
};
pub use tunnel::TunnelFailure;

/// Waits for one launch capability, then serves that durable machine until it is released.
///
/// This is the body of the host process a managed Launch starts. It is public because the
/// command-line binary is the executable that re-enters here, and it is not a lifecycle
/// operation: a caller drives the machine it serves through [`LocalRuntime`], never through this.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[must_use]
pub fn host_machine() -> i32 {
    backend::host_machine()
}

/// Records the build of the binary that holds machines in this process.
///
/// A jailed worker states the release and commit it was built as before anything is asked of it,
/// and a worker from another build is refused. This library cannot read the commit its binary
/// was built from, so the binary states it once at start with `soma_version::build!()`. Without
/// this call a worker's control protocol and release are still compared, and its commit is not.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub fn declare_build(build: &soma_version::Build) {
    soma_vmm::control::declare_supervisor_build(build);
}

/// Other targets hold no jailed worker, so there is nothing to compare a build with.
#[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
pub const fn declare_build(_build: &soma_version::Build) {}

/// Waits until the configured Host Runtime serves, for at most `limit`.
///
/// `soma-hostd` settles the Instances of its ledger before it serves, so a service started beside
/// it calls this before it opens a runtime, which refuses at once when nothing serves. It returns
/// immediately where no Host Runtime is configured, and it reports nothing: the opening decides.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub fn await_host_runtime(limit: std::time::Duration) {
    backend::await_host_runtime(limit);
}

/// Other targets have no Host Runtime to wait for.
#[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
pub const fn await_host_runtime(_limit: std::time::Duration) {}

/// Creates sterile machine-host processes before a hosted KVM service accepts traffic.
///
/// A sterile host owns no VM or Instance and only removes process creation from Launch latency.
///
/// # Errors
///
/// Returns a backend-unavailable failure when the bounded process set cannot be created.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub fn prewarm_machine_hosts(target: usize) -> Result<(), LocalFailure> {
    backend::prewarm_machine_hosts(target)
        .map_err(|_| LocalFailure::new(LocalFailureKind::BackendUnavailable))
}

/// Non-KVM targets have no machine-host process to prepare.
///
/// # Errors
///
/// This target-gated compatibility implementation cannot fail.
#[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
pub const fn prewarm_machine_hosts(_target: usize) -> Result<(), LocalFailure> {
    Ok(())
}

/// Prepares the pool of machines before a hosted KVM service accepts traffic.
///
/// A persisted prewarm set under `state_root` wins over the environment's single shape; without
/// one the environment applies as it always did, and `workers` is the number of spares.
///
/// # Errors
///
/// Returns a backend-unavailable failure when the bounded process set cannot be created.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub fn start_prewarm(state_root: &std::path::Path, workers: usize) -> Result<(), LocalFailure> {
    backend::start_prewarm(state_root, workers)
        .map_err(|_| LocalFailure::new(LocalFailureKind::BackendUnavailable))
}

/// Non-KVM targets prepare nothing.
///
/// # Errors
///
/// This target-gated compatibility implementation cannot fail.
#[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
pub const fn start_prewarm(
    _state_root: &std::path::Path,
    _workers: usize,
) -> Result<(), LocalFailure> {
    Ok(())
}

/// Replaces the desired prewarm set, whole or not at all, and reads it back.
///
/// # Errors
///
/// Returns the named refusal: an unknown reference, an invalid or over-budget set, or a set that
/// could not be persisted.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub fn set_prewarm_targets(targets: &[PrewarmTarget]) -> Result<PrewarmStatus, PrewarmError> {
    backend::set_prewarm_targets(targets, None)
}

/// Replaces the desired prewarm set only while it is still at `if_revision`.
///
/// `None` replaces it whatever it is, as [`set_prewarm_targets`] does.
///
/// # Errors
///
/// Returns [`PrewarmError::RevisionMismatch`] with the current revision when the set changed
/// since the caller read it, and otherwise what [`set_prewarm_targets`] returns.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub fn set_prewarm_targets_if(
    targets: &[PrewarmTarget],
    if_revision: Option<&str>,
) -> Result<PrewarmStatus, PrewarmError> {
    backend::set_prewarm_targets(targets, if_revision)
}

/// Non-KVM targets prepare nothing, so a set is refused.
///
/// # Errors
///
/// Always [`PrewarmError::Unsupported`].
#[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
pub const fn set_prewarm_targets_if(
    _targets: &[PrewarmTarget],
    _if_revision: Option<&str>,
) -> Result<PrewarmStatus, PrewarmError> {
    Err(PrewarmError::Unsupported)
}

/// Non-KVM targets prepare nothing, so a set is refused.
///
/// # Errors
///
/// Always [`PrewarmError::Unsupported`].
#[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
pub const fn set_prewarm_targets(
    _targets: &[PrewarmTarget],
) -> Result<PrewarmStatus, PrewarmError> {
    Err(PrewarmError::Unsupported)
}

/// The desired prewarm set and what exists.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[must_use]
pub fn prewarm_status() -> PrewarmStatus {
    backend::prewarm_status()
}

/// Non-KVM targets have nothing prepared.
#[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
#[must_use]
pub const fn prewarm_status() -> PrewarmStatus {
    PrewarmStatus {
        revision: String::new(),
        source: Source::EnvDefault,
        persisted_error: None,
        budget_mib: 0,
        committed_mib: 0,
        unprimed_target: 0,
        unprimed_prepared: 0,
        targets: Vec::new(),
        uncovered_demand: Vec::new(),
    }
}

/// Plans, and when asked applies, the release of prepared Generations this host no longer needs.
///
/// `instances` reads what the durable store says holds a Generation. It is asked once before the
/// plan and, when the plan is applied, once more after the entries are out of the root, so a
/// launch that recorded itself in between puts its entry back instead of losing it (ADR 0054).
///
/// # Errors
///
/// Returns the named refusal: a request that could remove what its caller needs, a store that
/// cannot be read, holders that cannot be read, or another prune in progress.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub fn prune_prepared(
    request: &PruneRequest,
    instances: &mut dyn FnMut() -> Result<InstanceHolds, String>,
) -> Result<PrunePlan, PruneError> {
    request.validate()?;
    backend::prune_prepared(request, instances)
}

/// Non-KVM targets have no prepared store.
///
/// # Errors
///
/// The request's own refusal, and otherwise [`PruneError::Unsupported`].
#[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
pub fn prune_prepared(
    request: &PruneRequest,
    _instances: &mut dyn FnMut() -> Result<InstanceHolds, String>,
) -> Result<PrunePlan, PruneError> {
    request.validate()?;
    Err(PruneError::Unsupported)
}

/// A durable machine host is a Linux `x86_64` capability, and no other target can serve one.
#[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
#[must_use]
pub const fn host_machine() -> i32 {
    1
}
pub use config::LocalRuntimeConfig;
pub use error::{LocalFailure, LocalFailureKind};
pub use file_store::{FileStateStore, SERVICE_DIRECTORY};
pub use runtime::LocalRuntime;
pub use suspension::{
    EarlierResume, RESUME_GENERATION_FILE, ResumeRequest, SuspendRequest, Suspended,
    SuspensionFailure,
};

mod protocols;
pub use protocols::PROTOCOLS;
