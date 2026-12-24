#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackendFailureKind {
    Unsupported,
    Unavailable,
    ResourceConflict,
    /// The machine could not take the request now, and is as it was before it.
    ///
    /// It served other requests for as long as this one waited for its turn, or the caller's own
    /// process could not reach it, for want of a descriptor for example, or the caller of a file
    /// operation went away while it waited, so the request was never sent. Or the request was a
    /// pause that a virtual CPU was too slow for, or that a disk request on the host held up,
    /// which was taken back whole. In each case nothing ran, the guest runs on, and the same request may be sent
    /// again. A backend that sent any other request answers [`Self::Unavailable`].
    MachineBusy,
    /// The request was refused because the sandbox is paused.
    SandboxPaused,
    WorkloadRejected,
    /// The request's shape is one its Generation cannot give: more vCPUs than it booted, memory
    /// below its boot memory or above its memory ceiling, or another disk size than it carries.
    ///
    /// Distinct from [`Self::WorkloadRejected`] so a placer can tell a size it should not have
    /// offered from a request that is wrong in some other way; neither is helped by retrying.
    ShapeMisfit,
    /// The host has no room for this machine now; another host, or this one later, may.
    ///
    /// Apart from [`Self::WorkloadRejected`], which is a request no host would run, so a caller
    /// places this one elsewhere instead of fixing the request. A suspension fails with it before
    /// its guest is told anything, when the host may have no room for the Suspension.
    CapacityExhausted,
    /// The host's volume store was busy: another request held the volume, the Instance or the
    /// store's turn for longer than one waits, or the volume is in use. The request can be sent
    /// again a bounded number of times, because a volume can stay in use (ADR 0053).
    ///
    /// Apart from [`Self::ResourceConflict`], which a live holder keeps until it ends.
    VolumeBusy,
    /// The launch required a prepared machine and none was ready for its shape, so nothing was
    /// built. Another host, or this one once its pool refills, may serve it.
    PreparedPoolShort,
    /// The launch required a prepared machine and this backend never serves this request from
    /// one, whatever its pool holds, so nothing was built and asking this host again is no help.
    ///
    /// Apart from [`Self::PreparedPoolShort`], which a refilled pool clears: a backend that keeps
    /// no prepared machines, or a request it always restores on demand, answers this instead.
    PreparedNotOffered,
    /// The resident checkpoint cannot be restored on this host profile.
    CheckpointIncompatible,
    /// The sandbox's guest agent cannot decode this command (an argument longer than it carries),
    /// so it was refused with nothing sent; the sandbox is kept, and its Generation must be
    /// captured again with a newer agent for the command to run.
    GuestAgentOutdated,
    IsolationFailure,
    GuestFailure,
    Timeout,
    OutputLimit,
    CleanupFailure,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BackendFailure {
    kind: BackendFailureKind,
    occurred_at_ns: u64,
}

impl BackendFailureKind {
    /// Whether a suspension that failed so was never started, and its machine runs on.
    pub(crate) const fn suspends_nothing(self) -> bool {
        matches!(self, Self::MachineBusy | Self::CapacityExhausted)
    }
}

impl BackendFailure {
    #[must_use]
    pub const fn new(kind: BackendFailureKind, occurred_at_ns: u64) -> Self {
        Self {
            kind,
            occurred_at_ns,
        }
    }

    #[must_use]
    pub const fn kind(&self) -> BackendFailureKind {
        self.kind
    }

    #[must_use]
    pub const fn occurred_at_ns(&self) -> u64 {
        self.occurred_at_ns
    }
}
