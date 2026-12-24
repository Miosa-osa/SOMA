use serde::{Deserialize, Serialize};

use crate::{
    BackendKind, ExecutionReceipt, InstanceId, MachineName, MachineShape, OperationId,
    OperationKind, RequestFingerprint, StateRevision, TerminalStatus, WorkloadIdentity,
};

pub(super) const STATE_SCHEMA_VERSION: u16 = 2;

#[derive(Clone, PartialEq, Eq, Serialize)]
pub(in crate::engine) struct DurableMachine {
    pub(super) schema_version: u16,
    pub(in crate::engine) instance_id: InstanceId,
    pub(in crate::engine) phase: DurablePhase,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub(in crate::engine) enum DurablePhase {
    Launching {
        intent: Box<LaunchIntent>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prior_stop: Option<Box<DurableMachine>>,
        /// A destroy, or a stop that ends commands, that stopped waiting for the Instance turn
        /// claimed this launch. The launch that wrote the record cannot publish its machine
        /// over the claim and ends the record itself, and no launch is admitted over it. Left
        /// behind, it is moved on by a destroy, or by a stop and the same start sent again.
        /// Older builds refuse the member, so it is written only when true (ADR 0105).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        ending: bool,
    },
    Active {
        active: Box<ActiveMachine>,
    },
    Executing {
        active: Box<ActiveMachine>,
        operation_id: OperationId,
        request_fingerprint: RequestFingerprint,
    },
    Terminating {
        active: Box<ActiveMachine>,
        operation: OperationKind,
        operation_id: OperationId,
        request_fingerprint: RequestFingerprint,
    },
    Recovery {
        source: Box<RecoverySource>,
        installed: bool,
    },
    Terminal {
        basis: Box<TerminalBasis>,
        operation: OperationKind,
        operation_id: OperationId,
        request_fingerprint: RequestFingerprint,
        receipt: Box<ExecutionReceipt>,
    },
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "basis", rename_all = "snake_case", deny_unknown_fields)]
pub(in crate::engine) enum TerminalBasis {
    Launch {
        intent: Box<LaunchIntent>,
        /// The launch that ended here was admitted over a record that already told of the same
        /// launch operation without saying it never ran: an attempt left launching, a machine
        /// it had run, or a destroy of either. Its failure says nothing of that earlier attempt.
        /// It is also set when this launch's own backend answered with a machine that was then
        /// not published. Either way the record does not say that no guest ran.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        relaunched: bool,
    },
    Active {
        active: Box<ActiveMachine>,
    },
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::engine) struct RecoverySource {
    pub(in crate::engine) owner: MachineName,
    pub(in crate::engine) checkpoint: OperationId,
    pub(in crate::engine) generation: crate::GenerationId,
    pub(in crate::engine) receipt_digest: crate::GenerationId,
    pub(in crate::engine) backend: BackendKind,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::engine) struct LaunchIntent {
    pub(in crate::engine) operation_id: OperationId,
    pub(in crate::engine) machine_name: Option<MachineName>,
    pub(in crate::engine) workload: WorkloadIdentity,
    pub(in crate::engine) requested_shape: MachineShape,
    pub(in crate::engine) backend: BackendKind,
    pub(in crate::engine) request_fingerprint: RequestFingerprint,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::engine) struct ActiveMachine {
    pub(in crate::engine) launch_receipt: ExecutionReceipt,
    #[serde(default)]
    pub(in crate::engine) completed_executions: Vec<ExecutionTombstone>,
}

#[derive(Clone, PartialEq, Eq)]
pub(in crate::engine) struct ExecutionTombstone {
    pub(in crate::engine) operation_id: OperationId,
    pub(in crate::engine) request_fingerprint: RequestFingerprint,
    pub(in crate::engine) terminal_status: TerminalStatus,
    pub(in crate::engine) receipt_digest: RequestFingerprint,
}

pub(in crate::engine) struct VersionedMachine {
    pub(in crate::engine) revision: StateRevision,
    pub(in crate::engine) machine: DurableMachine,
}
