//! What a guest did around the capture of its machine.

use serde::{Deserialize, Serialize};

/// How the capture of a machine and the workload inside it met.
///
/// It is a note beside a checkpoint and no part of its identity: nothing that restores, copies,
/// exports or discards one looks at it. The guest is the only witness to most of it, so it is
/// evidence for the owner of that guest and authorizes nothing.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct CheckpointGuest {
    /// Whether the workload's programs stood still while the machine was read.
    pub programs: CheckpointPrograms,
    /// How long they stood still in the machine that runs on, the pause of the whole machine
    /// included. Absent when they did not, or when nobody can say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stopped_ms: Option<u32>,
    /// Whether the guest wrote its files to its disks first.
    pub flush: CheckpointFlush,
}

/// Whether the programs stood still from before the capture until each machine that runs on,
/// the source and every copy, had random state of its own.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckpointPrograms {
    /// Every one of them.
    Frozen,
    /// All were asked to, and not all were seen to stand still in time.
    Incomplete,
    /// This guest cannot hold them, so they ran until the machine itself was paused.
    Unsupported,
    /// The guest did not answer in time, and the capture did not wait for it.
    NoAnswer,
    /// Nothing was noted: an earlier build took the checkpoint, or it was imported.
    Unknown,
}

/// Whether what the programs had written when the checkpoint was asked for is on the disks.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckpointFlush {
    /// The caller did not ask for it.
    NotRequested,
    /// All of it.
    Written,
    /// The caller's time ran out first.
    TimedOut,
    /// A disk or a filesystem refused.
    Failed,
    /// This guest does not know the request.
    Unsupported,
    /// The guest did not answer in time.
    NoAnswer,
    /// Nothing was noted, as for [`CheckpointPrograms::Unknown`].
    Unknown,
}

impl CheckpointGuest {
    /// The longest a caller may give a guest to write its files.
    pub const MAX_FLUSH_MILLIS: u32 = 300_000;

    /// The note of a checkpoint that has none.
    pub const UNKNOWN: Self = Self {
        programs: CheckpointPrograms::Unknown,
        stopped_ms: None,
        flush: CheckpointFlush::Unknown,
    };
}
