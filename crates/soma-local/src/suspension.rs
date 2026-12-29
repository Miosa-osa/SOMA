//! Suspending a managed Machine into a sealed Suspension, and resuming one as a new Instance
//! (ADR 0034).
//!
//! A suspension reads the running machine into a staging directory, ends the Instance with a
//! `Suspended` receipt, and seals the three members under a fresh data key in this host's store;
//! the plaintext is removed once sealed. A resume decrypts the members, launches a new Instance
//! that restores them instead of its Generation's snapshot, and destroys the Suspension once that
//! Instance runs, so one Suspension resumes at most once.

use std::path::Path;

use soma::{
    ExecutionReceipt, InstanceId, ManagedFailure, OciImage, OperationId, SuspendMachineRequest,
};

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod custody;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod grace;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod holds;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod host_key;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod lost;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod profile;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod ready;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod resume;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod seal;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod size;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod spent;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod store;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod sweep;
#[cfg(all(test, target_os = "linux", target_arch = "x86_64"))]
mod tests;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub(crate) use {
    custody::Mark,
    lost::note as note_lost_writes,
    ready::not_suspended,
    size::note as note_vcpus,
    store::{Suspensions, now_unix, suspension_id},
    sweep::begin as begin_sweeping,
};

/// The file a resume directory names its Generation in, which the launch checks before it
/// restores anything: members captured over one root must never run over another.
pub const RESUME_GENERATION_FILE: &str = "generation";

/// What a caller asks of a suspension.
#[derive(Clone, Debug)]
pub struct SuspendRequest {
    pub operation_id: OperationId,
    pub instance_id: InstanceId,
    /// Who owns the Suspension; it is bound into the sealed header.
    pub tenant: String,
    /// The image the Instance was launched from, kept so a resume need not name it again.
    pub image: Option<OciImage>,
    /// How long the Suspension is kept, capped at the store's ceiling.
    pub retention_secs: u64,
}

/// A sealed Suspension.
#[derive(Clone, Debug)]
pub struct Suspended {
    /// The Suspension's identity, 32 lowercase hexadecimal characters.
    pub suspension_id: String,
    pub expires_unix: u64,
    /// The plaintext bytes sealed: memory, private head and machine state.
    pub sealed_bytes: u64,
    /// Whether the host's disk refused writes of the sandbox while it ran, most often because it
    /// was full. The Suspension's own disk then lacks them. A machine host of an earlier build
    /// does not say, and reads as none.
    pub writes_lost: bool,
    /// The receipt that ended the Instance.
    pub receipt: ExecutionReceipt,
}

/// What a caller asks of a resume.
#[derive(Clone, Debug)]
pub struct ResumeRequest {
    pub operation_id: OperationId,
    /// The new Instance; a resume never reuses the suspended one's identity.
    pub instance_id: InstanceId,
    pub suspension_id: String,
    /// The image to resolve the Generation from, when the suspension did not keep one.
    pub image: Option<OciImage>,
    /// Asks the host not to end the resumed machine for idleness (ADR 0102).
    ///
    /// A Suspension does not record what its machine was launched with, so a resume states it.
    pub keep_alive: bool,
}

/// A resume sent earlier under the same operation, which took the Suspension it names.
#[derive(Clone, Debug)]
pub struct EarlierResume {
    /// The Instance it launched or began to launch.
    pub instance_id: InstanceId,
    /// Whose Suspension it was. Nobody else may be told that there was one.
    pub tenant: String,
    /// The receipt of its launch, while that Instance is on record as running.
    pub receipt: Option<ExecutionReceipt>,
}

/// Why a suspension or a resume did not happen.
#[derive(Debug)]
pub enum SuspensionFailure {
    /// The engine's typed failure; `Backend(Unsupported)` means the Instance keeps running.
    Managed(ManagedFailure),
    /// No Suspension of that identity is held here.
    Unknown,
    /// The Suspension expired. The sweep destroys it if it is still here.
    Expired,
    /// The Suspension was taken under another processor profile: on another processor, or on this
    /// one before a kernel or microcode update changed what it reports.
    OtherHost,
    /// Neither the request nor the Suspension names an image to resume from.
    NoImage,
    /// The read started and failed: the Instance has ended, and its receipt says Failed.
    Lost(Box<ExecutionReceipt>),
    /// The Instance was suspended and has ended, but the store went on refusing the members, or
    /// the state store refused to record the end. The members are gone, unless only their name
    /// could not be synced: the same suspension sent again is then answered.
    Unsealed(String),
    /// The suspension store could not be read or written, or has no room for another Suspension.
    Store(String),
}

impl SuspensionFailure {
    /// Whether the suspension that failed so ended its Instance.
    #[must_use]
    pub const fn ended(&self) -> bool {
        matches!(self, Self::Lost(_) | Self::Unsealed(_))
    }
}

impl From<ManagedFailure> for SuspensionFailure {
    fn from(failure: ManagedFailure) -> Self {
        Self::Managed(failure)
    }
}

/// The answer of a runtime that cannot suspend: the Instance keeps running.
#[cfg_attr(all(target_os = "linux", target_arch = "x86_64"), allow(dead_code))]
pub(crate) const fn unsupported() -> SuspensionFailure {
    SuspensionFailure::Managed(ManagedFailure::Backend(
        soma::BackendFailureKind::Unsupported,
    ))
}

/// The engine request that reads one Instance into a staging directory.
#[cfg_attr(
    not(all(target_os = "linux", target_arch = "x86_64")),
    allow(dead_code)
)]
pub(crate) fn engine_request(request: &SuspendRequest, staging: &Path) -> SuspendMachineRequest {
    SuspendMachineRequest::new(
        request.operation_id.clone(),
        request.instance_id.clone(),
        staging.to_path_buf(),
    )
}
