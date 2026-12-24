//! What the admission of a launch answers, and what the launch then carries to its end.

use crate::engine::machine_state::DurableMachine;

pub(super) enum LaunchAdmission {
    Proceed(Admitted),
    Replay(Box<crate::ExecutionReceipt>),
}

/// A launch that goes on, against the record it left at `revision`.
pub(super) struct Admitted {
    pub(super) revision: crate::StateRevision,
    /// The stopped record, or the imported recovery, the launch restores.
    pub(super) prior_stop: Option<Box<DurableMachine>>,
    /// The record of an ended or lost machine this launch took the place of. A launch refused
    /// before anything was built puts it back: it may be all that names the checkpoints of the
    /// Instance.
    pub(super) replaced: Option<Box<DurableMachine>>,
    /// The record it was admitted over already told of the same launch operation without saying
    /// it never ran; see [`super::settled::leaves_launch_unknown`].
    pub(super) relaunched: bool,
}

impl Admitted {
    /// A launch over no record, or over what an earlier attempt of itself left.
    pub(super) const fn fresh(revision: crate::StateRevision, relaunched: bool) -> Self {
        Self {
            revision,
            prior_stop: None,
            replaced: None,
            relaunched,
        }
    }
}
