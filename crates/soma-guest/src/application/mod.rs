mod command;
mod filesystem;
mod frame;
mod guest;
mod hold;
mod host;
mod operation;
mod output;
mod pty;
mod terminal;

pub use command::{
    CommandContext, EnvironmentPair, FIXED_BODY_SIZE, GuestCommand, LEVEL_TWO_ARGUMENT_BYTES,
    MAX_ARGUMENT_BYTES, MAX_ARGUMENTS, MAX_ENVIRONMENT, MAX_FIELD_BYTES, MAX_STDIN_BYTES,
    MAX_TIMEOUT_MILLIS, MAX_USER_BYTES,
};
pub(crate) use filesystem::check_path;
pub use filesystem::{
    DetailedEntry, DirectoryEntry, EntryKind, FileFailure, FileOutcome, FileRequest,
    MAX_BULK_CHUNK_BYTES, MAX_CHUNK_BYTES, MAX_ENTRIES, MAX_FILE_MODE, MAX_PATH_BYTES,
};
pub use guest::GuestMessage;
pub use hold::{FlushOutcome, HoldOutcome, HoldRequest, ProgramHold};
pub use host::HostMessage;
pub use operation::OperationId;
pub use output::{MAX_OUTPUT_CHUNK_BYTES, OutputChunk};
pub use pty::{
    MAX_PTY_CHUNK_BYTES, MAX_PTY_COLUMNS, MAX_PTY_ROWS, MAX_PTY_WAIT_MILLIS, PtyFailure,
    PtyOutcome, PtyRequest, PtySize,
};
pub use terminal::{TerminalReport, TerminalStatus};

use crate::MAX_RECORD_PAYLOAD;

pub(crate) const HEADER_SIZE: usize = 28;
/// The largest body any one application message may carry inside one authenticated record.
///
/// This is the whole-message ceiling rather than a per-field one: every codec here bounds its own
/// fields as well, and the aggregate is what a single record can actually hold. It is public
/// because a host that decides whether a request is worth sending has to make that decision
/// against the same number this codec applies, and an aggregate a caller cannot see is one it
/// will rediscover as a failed message.
pub const MAX_BODY_SIZE: usize = MAX_RECORD_PAYLOAD - HEADER_SIZE;

mod extra_volume;
mod workspace;
pub use extra_volume::{
    EXTRA_VOLUME_SLOT_COUNT, ExtraVolumeAction, ExtraVolumeOutcome, ExtraVolumeRequest,
    ExtraVolumeStatus,
};
pub use workspace::{WorkspaceAction, WorkspaceOutcome};
