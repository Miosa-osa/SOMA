//! Outcome receipt wrappers returned by managed engine operations.

use crate::{CapturedOutput, ExecutionReceipt, MachineState};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MachineLaunch {
    pub(in crate::engine) receipt: ExecutionReceipt,
}

impl MachineLaunch {
    #[must_use]
    pub const fn receipt(&self) -> &ExecutionReceipt {
        &self.receipt
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MachineExecution {
    pub(in crate::engine) receipt: ExecutionReceipt,
    pub(in crate::engine) output: CapturedOutput,
}

impl MachineExecution {
    #[must_use]
    pub const fn receipt(&self) -> &ExecutionReceipt {
        &self.receipt
    }

    #[must_use]
    pub const fn output(&self) -> &CapturedOutput {
        &self.output
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MachineStop {
    pub(in crate::engine) receipt: ExecutionReceipt,
}

impl MachineStop {
    #[must_use]
    pub const fn receipt(&self) -> &ExecutionReceipt {
        &self.receipt
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MachineInspection {
    pub(in crate::engine) state: MachineState,
    pub(in crate::engine) receipt: ExecutionReceipt,
    pub(in crate::engine) machine_lost: bool,
}

impl MachineInspection {
    /// Whether the machine is gone without a stop: its worker died, or a command took it down.
    #[must_use]
    pub const fn machine_lost(&self) -> bool {
        self.machine_lost
    }

    #[must_use]
    pub const fn state(&self) -> MachineState {
        self.state
    }

    #[must_use]
    pub const fn receipt(&self) -> &ExecutionReceipt {
        &self.receipt
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MachineDestroy {
    pub(in crate::engine) receipt: ExecutionReceipt,
}

impl MachineDestroy {
    /// Wraps a graceful stop outcome when a host retains published checkpoints after teardown.
    #[must_use]
    pub fn from_stop(stop: MachineStop) -> Self {
        Self {
            receipt: stop.receipt,
        }
    }

    #[must_use]
    pub const fn receipt(&self) -> &ExecutionReceipt {
        &self.receipt
    }
}
