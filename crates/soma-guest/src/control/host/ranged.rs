//! Byte ranges of a file, and the guest API level probe.
//!
//! These are guest API level 2 operations. A host must learn the level with
//! [`RepairedHostControl::probe_guest_api`] before it sends one, because an older guest rejects
//! an unknown request tag as a protocol fault and ends the session. Level 3 is a command with an
//! argument longer than [`crate::LEVEL_TWO_ARGUMENT_BYTES`], under the same rule.

use std::{collections::VecDeque, time::Instant};

use crate::{
    FileFailure, FileOutcome, FileRequest, MAX_BULK_CHUNK_BYTES, MAX_CHUNK_BYTES, OperationId,
};

use super::super::deadline;
use super::super::error::{ControlError, ControlFailureClass, ControlStage};
use super::whole_file::WholeFileWrite;
use super::{HostControlIo, RepairedHostControl};

pub(super) mod probe;
mod read;

/// Maximum concurrent in-flight 60 KiB chunk writes pipelined over the legacy Noise stream.
///
/// Eight 61.5 KiB records (~492 KiB) fit well inside the host's 2 MiB vsock TX queue so the
/// host never stalls waiting on guest replies while keeping `v12` guests continuously saturated.
const WRITE_PIPELINE_DEPTH: usize = 8;

/// Maximum concurrent in-flight 512 KiB chunk writes pipelined over an AES-256-GCM bulk stream.
///
/// Three 512 KiB records (~1.5 MiB) fit cleanly within both the host 2 MiB vsock TX buffer and
/// the level-9 guest's 4 MiB vsock receive buffer.
const BULK_WRITE_PIPELINE_DEPTH: usize = 3;

/// The virtual directory a probe reads `<prefix><nonce>` under.
///
/// The agent answers from memory without touching the disk, so a file a tenant planted at this
/// path can never be mistaken for the answer: the answer must echo a nonce the guest saw for the
/// first time in the probe itself.
pub const GUEST_API_PROBE_PREFIX: &[u8] = b"/.soma/guest-api/";

/// Longest nonce a probe may carry.
pub const MAX_PROBE_NONCE_BYTES: usize = 64;

/// What a probe learned about the guest.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GuestApi {
    /// The guest speaks only the original file protocol.
    Legacy,
    /// The guest echoed the nonce and named this level.
    Level(u8),
}

const INTEGRATED_LIFECYCLE_LEVEL: u8 = 5;

#[cfg(test)]
#[test]
fn ambiguous_development_level_does_not_admit_either_lifecycle_operation() {
    let old = GuestApi::Level(4);
    assert!(old.has_long_arguments());
    assert!(!old.has_suspend());
    assert!(!old.has_network_recovery());

    let integrated = GuestApi::Level(crate::GUEST_API_LEVEL);
    assert!(integrated.has_suspend());
    assert!(integrated.has_network_recovery());
}

impl GuestApi {
    /// Whether the guest accepts authenticated workspace mount requests.
    #[must_use]
    pub const fn has_workspace_mounts(self) -> bool {
        matches!(self, Self::Level(level) if level >= 6)
    }

    /// Whether the guest can hold the workload's programs still around a capture.
    #[must_use]
    pub const fn has_program_hold(self) -> bool {
        matches!(self, Self::Level(level) if level >= 7)
    }

    /// Whether the guest accepts authenticated extra data-volume mount transitions (`/mnt/volumes/0..3`).
    #[must_use]
    pub const fn has_extra_volumes(self) -> bool {
        matches!(self, Self::Level(level) if level >= 8)
    }

    /// Whether the guest supports negotiated AES-256-GCM 512 KiB bulk file framing.
    #[must_use]
    pub const fn has_bulk_files(self) -> bool {
        matches!(self, Self::Level(level) if level >= 9)
    }

    /// Whether this guest answers level 2 file requests: stat, rename, ranges, and chmod.
    #[must_use]
    pub const fn has_ranged_files(self) -> bool {
        matches!(self, Self::Level(level) if level >= 2)
    }

    /// Whether this guest installs fresh network identity when reconnecting a checkpoint.
    #[must_use]
    pub const fn has_network_recovery(self) -> bool {
        matches!(self, Self::Level(level) if level >= INTEGRATED_LIFECYCLE_LEVEL)
    }

    /// Whether this guest accepts an argument up to [`crate::MAX_ARGUMENT_BYTES`] in one
    /// `Execute` record, which is level 3; an older one decodes at most
    /// [`crate::LEVEL_TWO_ARGUMENT_BYTES`].
    #[must_use]
    pub const fn has_long_arguments(self) -> bool {
        matches!(self, Self::Level(level) if level >= 3)
    }

    /// Whether this guest accepts Suspend on the integrated lifecycle contract (ADR 0060).
    #[must_use]
    pub const fn has_suspend(self) -> bool {
        matches!(self, Self::Level(level) if level >= INTEGRATED_LIFECYCLE_LEVEL)
    }
}

/// One ranged write: where it goes and what it carries.
#[derive(Clone, Copy)]
pub struct RangeWrite<'a> {
    /// Absolute guest path.
    pub path: &'a [u8],
    /// Byte offset to write at.
    pub offset: u64,
    /// Whether a missing file is created.
    pub create: bool,
    /// Whether the file ends where this write ends.
    pub shorten: bool,
    /// The bytes to write.
    pub bytes: &'a [u8],
}

/// The result of reading a byte range.
#[derive(Clone, Eq, PartialEq)]
pub enum RangeRead {
    /// The bytes read, with whether the file ended within them.
    Bytes {
        /// At most the length asked for.
        bytes: Vec<u8>,
        /// Whether the read reached the end of the file.
        end: bool,
    },
    /// The range asked for more than the caller admitted, so nothing was sent.
    TooLarge,
    /// The guest did not perform the read.
    Failed(FileFailure),
}

impl core::fmt::Debug for RangeRead {
    /// Reports the shape and never the bytes, which are tenant data.
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Bytes { bytes, end } => {
                write!(formatter, "Bytes({} bytes, end: {end})", bytes.len())
            }
            Self::TooLarge => formatter.write_str("TooLarge"),
            Self::Failed(failure) => write!(formatter, "Failed({failure})"),
        }
    }
}

impl<I: HostControlIo> RepairedHostControl<I> {
    /// Writes `bytes` into a file at `offset`, refusing more than `maximum` bytes.
    ///
    /// Only the first record may create the file and only the last may shorten it, so a range
    /// write that does not ask to shorten never cuts off what follows it.
    ///
    /// # Errors
    ///
    /// Returns a redacted File error after poisoning the transport exactly once, including when
    /// the guest answers a write with anything but the exact count of bytes it was handed.
    pub fn write_range(
        self,
        write: RangeWrite<'_>,
        maximum: usize,
    ) -> Result<(Self, WholeFileWrite), ControlError> {
        self.write_range_until(write, maximum, deadline::file_work())
    }

    /// [`Self::write_range`] with an explicit whole-transfer deadline.
    pub(super) fn write_range_until(
        mut self,
        write: RangeWrite<'_>,
        maximum: usize,
        deadline: Instant,
    ) -> Result<(Self, WholeFileWrite), ControlError> {
        let RangeWrite {
            path,
            offset,
            create,
            shorten,
            bytes,
        } = write;
        if bytes.len() > maximum {
            return Ok((self, WholeFileWrite::TooLarge));
        }
        let (chunk_limit, pipeline_depth) = if self.channel.is_bulk() {
            (MAX_BULK_CHUNK_BYTES, BULK_WRITE_PIPELINE_DEPTH)
        } else {
            (MAX_CHUNK_BYTES, WRITE_PIPELINE_DEPTH)
        };
        let mut position = offset;
        let mut remaining = bytes;
        let mut first = true;
        let mut in_flight: VecDeque<(OperationId, u64)> = VecDeque::with_capacity(pipeline_depth);
        let mut done_sending = false;
        loop {
            // When creating a new file, wait for the first chunk before pipelining follow-ups so
            // a refused create never queues additional write records against a missing target.
            let depth = if first && create { 1 } else { pipeline_depth };
            while !done_sending && in_flight.len() < depth {
                let (chunk, rest) = remaining.split_at(remaining.len().min(chunk_limit));
                let last = rest.is_empty();
                let expected = u64::try_from(chunk.len()).unwrap_or(u64::MAX);
                let operation = self.send_file_request(
                    FileRequest::Write {
                        path: path.into(),
                        offset: position,
                        create: create && first,
                        shorten: shorten && last,
                        bytes: chunk.into(),
                    },
                    deadline,
                )?;
                in_flight.push_back((operation, expected));
                first = false;
                position = position.saturating_add(expected);
                remaining = rest;
                done_sending = last;
                if create && in_flight.len() == 1 && depth == 1 {
                    break;
                }
            }
            let Some((operation, expected)) = in_flight.pop_front() else {
                return Ok((self, WholeFileWrite::Written));
            };
            match self.receive_file_outcome(operation, deadline)? {
                FileOutcome::Written { bytes: written } if written == expected => {}
                FileOutcome::Failed(failure) => {
                    while let Some((pending, _)) = in_flight.pop_front() {
                        let _outcome = self.receive_file_outcome(pending, deadline)?;
                    }
                    return Ok((self, WholeFileWrite::Failed(failure)));
                }
                _ => {
                    return Err(self
                        .channel
                        .fail(ControlStage::File, ControlFailureClass::Protocol));
                }
            }
        }
    }
}
