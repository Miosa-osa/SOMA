//! The size of a machine between two questions to its host.

use soma_local::{DimensionState, ResizeOutcome};

use crate::autosize::decide;
use crate::autosize::guest::{Process, Reading, measure};

/// How many readings use the size a machine's host last stated before it is asked again. Only a
/// change this service did not make, or one the guest is slow to finish, is seen that late.
const SIZE_READINGS: u32 = 15;

/// The process that holds a machine and the size its host last stated.
#[derive(Clone, Copy, Debug)]
pub(in crate::autosize) struct Known {
    pub(super) process: Process,
    pub(super) size: decide::Size,
    /// Readings before the host is asked again.
    readings_left: u32,
}

impl Known {
    /// Nothing for a failed dimension: it reports what could still be said, which is not the size
    /// it has.
    pub(super) fn new(process: Process, outcome: &ResizeOutcome) -> Option<Self> {
        let failed = [outcome.cpu.state, outcome.memory.state].contains(&DimensionState::Failed);
        (!failed).then_some(Self {
            process,
            size: decide::Size {
                cpu_limit: outcome.cpu.applied,
                booted_cpu: outcome.cpu.booted,
                memory_mb: outcome.memory.total_mb,
                booted_mb: outcome.memory.booted_mb,
                ceiling_mb: outcome.memory.ceiling_mb,
            },
            readings_left: SIZE_READINGS,
        })
    }

    /// Reads the process, or nothing when it has ended.
    pub(super) fn read(&self) -> Option<Reading> {
        measure(self.process.0).filter(|reading| reading.process == self.process)
    }

    pub(super) const fn read_once(self) -> Self {
        Self {
            readings_left: self.readings_left.saturating_sub(1),
            ..self
        }
    }

    /// The same size, to be used for as long again because its host is busy.
    pub(super) const fn kept(self) -> Self {
        Self {
            readings_left: SIZE_READINGS,
            ..self
        }
    }

    pub(super) const fn is_recent(&self) -> bool {
        self.readings_left > 0
    }
}
