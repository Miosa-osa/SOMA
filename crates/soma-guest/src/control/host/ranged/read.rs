//! Read one bounded range of a guest file over the repaired control session.

use std::{collections::VecDeque, time::Instant};

use crate::OperationId;

use super::super::super::deadline;
use super::{
    ControlError, ControlFailureClass, ControlStage, FileOutcome, FileRequest, HostControlIo,
    MAX_CHUNK_BYTES, RangeRead, RepairedHostControl,
};

/// Maximum concurrent in-flight chunk reads pipelined over the authenticated stream.
///
/// Each request is ~60 bytes host-to-guest and each reply is at most ~61.5 KiB guest-to-host,
/// so 8 replies (~492 KiB) stay well within the host's 1 MiB vsock receive window without
/// deadlocking while eliminating per-chunk VM wake latency.
const READ_PIPELINE_DEPTH: usize = 8;

/// Pre-allocation cap for `collected` so large caller bounds do not reserve gigabytes up front.
const MAX_PREALLOC_BYTES: usize = 4 * 1024 * 1024;

impl<I: HostControlIo> RepairedHostControl<I> {
    /// Reads at most `length` bytes of a file from `offset`, refusing a range over `maximum`.
    ///
    /// # Errors
    ///
    /// Returns a redacted File error after poisoning the transport exactly once, including when
    /// the guest returns more than it was asked for or no progress without the end.
    pub fn read_range(
        self,
        path: &[u8],
        offset: u64,
        length: usize,
        maximum: usize,
    ) -> Result<(Self, RangeRead), ControlError> {
        self.read_range_until(path, offset, length, maximum, deadline::file_read())
    }

    /// [`Self::read_range`] with one deadline for all of its records.
    pub(in crate::control) fn read_range_until(
        mut self,
        path: &[u8],
        offset: u64,
        length: usize,
        maximum: usize,
        whole: Instant,
    ) -> Result<(Self, RangeRead), ControlError> {
        if length > maximum {
            return Ok((self, RangeRead::TooLarge));
        }
        if length == 0 {
            return Ok((
                self,
                RangeRead::Bytes {
                    bytes: Vec::new(),
                    end: false,
                },
            ));
        }
        let mut collected = Vec::with_capacity(length.min(MAX_PREALLOC_BYTES));
        let mut next_offset = offset;
        let mut scheduled = 0_usize;
        let mut depth = READ_PIPELINE_DEPTH;
        let mut in_flight: VecDeque<(OperationId, u64, usize)> = VecDeque::with_capacity(depth);
        loop {
            let deadline = deadline::file().min(whole);
            while in_flight.len() < depth && scheduled < length {
                let wanted = (length - scheduled).min(MAX_CHUNK_BYTES);
                let operation = self.send_file_request(
                    FileRequest::Read {
                        path: path.into(),
                        offset: next_offset,
                        length: u32::try_from(wanted).unwrap_or(u32::MAX),
                    },
                    deadline,
                )?;
                in_flight.push_back((operation, next_offset, wanted));
                next_offset = next_offset.saturating_add(u64::try_from(wanted).unwrap_or(u64::MAX));
                scheduled += wanted;
            }
            let Some((operation, chunk_offset, wanted)) = in_flight.pop_front() else {
                return Ok((
                    self,
                    RangeRead::Bytes {
                        bytes: collected,
                        end: false,
                    },
                ));
            };
            let outcome = self.receive_file_outcome(operation, deadline)?;
            let (bytes, end) = match outcome {
                FileOutcome::Read { bytes, end } => (bytes, end),
                FileOutcome::Failed(failure) => {
                    self.drain_in_flight(&mut in_flight, deadline)?;
                    return Ok((self, RangeRead::Failed(failure)));
                }
                _ => {
                    return Err(self
                        .channel
                        .fail(ControlStage::File, ControlFailureClass::Protocol));
                }
            };
            if bytes.len() > wanted || (bytes.is_empty() && !end) {
                return Err(self
                    .channel
                    .fail(ControlStage::File, ControlFailureClass::Protocol));
            }
            collected.extend_from_slice(&bytes);
            if end {
                self.drain_in_flight(&mut in_flight, deadline)?;
                return Ok((
                    self,
                    RangeRead::Bytes {
                        bytes: collected,
                        end: true,
                    },
                ));
            }
            if bytes.len() < wanted {
                // Short non-EOF read leaves a gap before any already-pipelined chunk: drain the
                // stale replies to keep the encrypted stream aligned and finish sequentially.
                self.drain_in_flight(&mut in_flight, deadline)?;
                next_offset =
                    chunk_offset.saturating_add(u64::try_from(bytes.len()).unwrap_or(u64::MAX));
                scheduled = collected.len();
                depth = 1;
            }
        }
    }

    /// Consumes outcomes for already-sent operations so the Noise session stays synchronized.
    fn drain_in_flight(
        &mut self,
        in_flight: &mut VecDeque<(OperationId, u64, usize)>,
        deadline: Instant,
    ) -> Result<(), ControlError> {
        while let Some((operation, _, _)) = in_flight.pop_front() {
            let _outcome = self.receive_file_outcome(operation, deadline)?;
        }
        Ok(())
    }
}
