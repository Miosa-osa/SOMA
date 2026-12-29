//! What a tenant keeps on one host, and the limits its plan sets on that (ADR 0119).

use soma::InstanceId;

use super::{CheckpointFailure, CheckpointReceipt};

/// The most checkpoints a tenant may have asked for on one host; `None` is no limit.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct CheckpointLimits {
    pub max_count: Option<u64>,
    pub max_bytes: Option<u64>,
}

/// One published checkpoint with the disk space it takes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct KeptCheckpoint {
    pub receipt: CheckpointReceipt,
    /// `None` when no tenant was recorded beside it.
    pub tenant: Option<String>,
    /// The blocks it holds on the filesystem. Blocks it shares with an older checkpoint of the
    /// same tenant are counted at the older one only.
    pub disk_bytes: u64,
    /// Whether the tenant asked for it. Only those count against [`CheckpointLimits`].
    pub tenant_requested: bool,
}

/// Which checkpoints of a host to list.
#[derive(Clone, Copy, Debug)]
pub enum CheckpointsOf<'a> {
    Everyone,
    Tenant(&'a str),
    Instance(&'a InstanceId),
}

/// Why a checkpoint that a tenant asked for was not taken.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TenantCheckpointFailure {
    /// The tenant would keep more than this many checkpoints it asked for on this host.
    TooMany(u64),
    /// The checkpoints it asked for would take more than this many bytes on this host.
    TooLarge(u64),
    Capture(CheckpointFailure),
}

impl From<CheckpointFailure> for TenantCheckpointFailure {
    fn from(failure: CheckpointFailure) -> Self {
        Self::Capture(failure)
    }
}
