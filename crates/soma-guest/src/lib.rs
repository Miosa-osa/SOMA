//! Authenticated guest-control protocol and semantic session owner.
//!
//! This crate owns the cryptographic session, byte transport, launch-page bytes, bounded
//! application codec, repair gate, and one-operation exchange state.
//! It does not map a confidential non-snapshot page, perform guest repair, execute a process,
//! or attest a Generation.
//!
//! Raw PSKs and handshake factories are intentionally not public API.
//!
//! ```compile_fail
//! use soma_guest::InstancePsk;
//! ```
//!
//! ```compile_fail
//! use soma_guest::InitiatorHandshake;
//! ```
//!
//! ```compile_fail
//! use soma_guest::ResponderHandshake;
//! ```
//!
//! ```compile_fail
//! use soma_guest::InitiatorAwaitingResponse;
//! ```
//!
//! ```compile_fail
//! use soma_guest::ResponderPendingResponse;
//! ```
//!
//! ```compile_fail
//! use soma_guest::AuthenticatedSession;
//! ```

#![forbid(unsafe_code)]

use std::time::Duration;

mod activation;
mod application;
mod binding;
mod capture_warm;
mod control;
mod error;
mod handshake;
mod launch_page;
mod record;
mod resolver;
mod secret;

pub use activation::{ActivationChallenge, ActivationReceipt, ActivationScope};
pub use application::{
    CommandContext, DetailedEntry, DirectoryEntry, EntryKind, EnvironmentPair, FIXED_BODY_SIZE,
    FileFailure, FileOutcome, FileRequest, FlushOutcome, GuestCommand, GuestMessage, HoldOutcome,
    HoldRequest, HostMessage, LEVEL_TWO_ARGUMENT_BYTES, MAX_ARGUMENT_BYTES, MAX_ARGUMENTS,
    MAX_BODY_SIZE, MAX_BULK_CHUNK_BYTES, MAX_CHUNK_BYTES, MAX_ENTRIES, MAX_ENVIRONMENT,
    MAX_FIELD_BYTES, MAX_FILE_MODE, MAX_OUTPUT_CHUNK_BYTES, MAX_PATH_BYTES, MAX_PTY_CHUNK_BYTES,
    MAX_PTY_COLUMNS, MAX_PTY_ROWS, MAX_PTY_WAIT_MILLIS, MAX_STDIN_BYTES, MAX_TIMEOUT_MILLIS,
    MAX_USER_BYTES, OperationId, OutputChunk, ProgramHold, PtyFailure, PtyOutcome, PtyRequest,
    PtySize, TerminalReport, TerminalStatus,
};
pub use binding::SessionBinding;
pub use capture_warm::{
    CaptureWarmError, CaptureWarmPlan, MAX_WARM_ARGUMENTS, MAX_WARM_COMMANDS, MAX_WARM_LINE_BYTES,
    MAX_WARM_PLAN_BYTES, WarmCommand,
};
pub use control::{
    CONTROL_VSOCK_PORT, ControlError, ControlFailureClass, ControlIo, ControlStage,
    EXECUTE_DELIVERY_GRACE, ExecuteOutcome, FILE_READ_BUDGET, FILE_WORK_BUDGET, FLUSH_BUDGET,
    GUEST_API_PROBE_PREFIX, GuestApi, GuestControl, GuestRequest, HostControl, HostControlIo,
    MAX_PROBE_NONCE_BYTES, OutputSource, Owed, OwedAnswer, RangeRead, RangeWrite,
    RepairedHostControl, SecretPlacement, SecretStage, WholeFileRead, WholeFileWrite,
};
pub use error::Error;
pub(crate) use handshake::{
    InitiatorAwaitingResponse, InitiatorHandshake, ResponderHandshake, ResponderPendingResponse,
};
pub use launch_page::{
    DeliveredHostLaunchMaterial, FORK_LAUNCH_PAGE_SCHEMA_VERSION, GuestLaunchMaterial,
    GuestSessionMaterial, HostLaunchMaterial, LAUNCH_PAGE_GUEST_ADDRESS,
    LAUNCH_PAGE_SCHEMA_VERSION, LAUNCH_PAGE_SIZE, LaunchNetwork,
};
pub(crate) use record::AuthenticatedSession;
pub use record::MAX_RECORD_PAYLOAD;
pub(crate) use secret::InstancePsk;
pub use secret::{
    DEFAULT_SECRET_FILE_MODE, MAX_SECRET_BYTES, ResponderKeypair, ResponderPrivateKey,
    ResponderPublicKey, SecretFile, SecretValue,
};

const NOISE_PATTERN: &str = "Noise_NKpsk0_25519_ChaChaPoly_BLAKE2s";

/// The version every application frame between a host and a guest agent carries.
///
/// A frame naming any other version is refused, so a host and a guest agent that disagree stop
/// at the first frame of the session instead of misreading one. A guest agent is built into each
/// Generation, so a host keeps accepting every version a Generation it still runs carries.
pub const APPLICATION_PROTOCOL_VERSION: u16 = 1;

/// The highest guest API level this release speaks (ADR 0051).
///
/// The guest agent answers it at the [`GUEST_API_PROBE_PREFIX`] probe, and a host sends a request
/// of a level only to a guest that answered at least that level, so any host and guest pair
/// interoperate. Level 2 adds stat, rename, ranged files, and detailed listings. Level 3 accepts
/// an argument up to [`MAX_ARGUMENT_BYTES`] bytes in one `Execute` record, where an older guest
/// decodes at most [`LEVEL_TWO_ARGUMENT_BYTES`].
/// Level 5 identifies an agent with both authenticated suspension and checkpoint network repair.
/// Level 6 adds authenticated workspace mount transitions.
/// Level 7 adds the hold of the workload's programs around a capture (ADR 0121).
/// Level 8 adds authenticated extra data-volume mount transitions (`/mnt/volumes/0..3`).
/// Level 9 adds negotiated AES-256-GCM bulk framing with 512 KiB file chunks.
/// Two earlier development branches each used level 4 for one of these features.
pub const GUEST_API_LEVEL: u8 = 9;

/// How long a guest keeps the programs of its workload held when nobody releases them.
///
/// A guest whose host is gone, or whose request to release them was lost, lets them go by itself
/// after this, once its random source is fresh. A host begins and ends the pause of a capture
/// well within it.
pub const PROGRAM_HOLD_LIMIT: Duration = Duration::from_secs(30);
/// How long a guest waits to see every program stopped before it answers that it could not.
pub const PROGRAM_STOP_BUDGET: Duration = Duration::from_secs(2);

pub use application::{
    EXTRA_VOLUME_SLOT_COUNT, ExtraVolumeAction, ExtraVolumeOutcome, ExtraVolumeRequest,
    ExtraVolumeStatus, WorkspaceAction, WorkspaceOutcome,
};

/// The console line a guest agent prints just before it ends a machine its guest shut down.
///
/// The machine contract boots the guest kernel without ACPI, so it has no power-off of its own,
/// and the guest kernel's lockdown refuses port access. The agent therefore ends every machine
/// through the keyboard-controller reset, and prints this line first for a shutdown: the host
/// reads it on the console at the reset and treats the end as a power-off, not a restart.
pub const POWER_OFF_LINE: &str = "soma-guest-agent: power off";

/// The console lines a guest agent prints when a restart is asked for inside its guest.
///
/// The agent also resets the machine when its session with the host breaks, and prints neither
/// then, which is how the host tells a restart from a lost machine.
pub const RESTART_REQUEST_LINES: [&str; 2] = [
    "soma-guest-agent: guest requested Restart",
    "soma-guest-agent: guest requested CtrlAltDel",
];
