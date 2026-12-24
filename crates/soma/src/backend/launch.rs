use crate::{
    BackendKind, DigestBinding, EffectiveNetwork, EffectiveShape, InstanceId, IsolationClass,
    MachineShape, OperationId, PreparationClass, VolumeAttachment, WorkloadIdentity,
};

#[derive(Clone, Copy)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "launch request carries independent optional launch booleans"
)]
pub struct LaunchRequest<'a, P> {
    operation_id: &'a OperationId,
    instance_id: &'a InstanceId,
    workload: &'a WorkloadIdentity,
    prepared: &'a P,
    shape: &'a MachineShape,
    volume: Option<&'a VolumeAttachment>,
    windowed: bool,
    resume: Option<&'a std::path::Path>,
    ephemeral_writeback: bool,
    huge_pages: bool,
    dedicated_cpu: bool,
    eco_cpu: bool,
    keep_alive: bool,
    require_prepared: bool,
}

impl<'a, P> LaunchRequest<'a, P> {
    pub const fn new(
        operation_id: &'a OperationId,
        instance_id: &'a InstanceId,
        workload: &'a WorkloadIdentity,
        prepared: &'a P,
        shape: &'a MachineShape,
    ) -> Self {
        Self {
            operation_id,
            instance_id,
            workload,
            prepared,
            shape,
            volume: None,
            windowed: false,
            resume: None,
            ephemeral_writeback: false,
            huge_pages: false,
            dedicated_cpu: false,
            eco_cpu: false,
            keep_alive: false,
            require_prepared: false,
        }
    }

    /// This request with the host asked not to end the machine for idleness (ADR 0090).
    #[must_use]
    pub const fn with_keep_alive(mut self, keep_alive: bool) -> Self {
        self.keep_alive = keep_alive;
        self
    }

    /// Whether the machine must outlive the idle ceiling of the process that holds it.
    #[must_use]
    pub const fn keep_alive(&self) -> bool {
        self.keep_alive
    }

    /// This request refused unless a prepared machine serves it (ADR 0090).
    #[must_use]
    pub const fn with_require_prepared(mut self, require_prepared: bool) -> Self {
        self.require_prepared = require_prepared;
        self
    }

    /// Whether the backend must refuse with [`crate::BackendFailureKind::PreparedPoolShort`]
    /// instead of building a machine on demand.
    #[must_use]
    pub const fn require_prepared(&self) -> bool {
        self.require_prepared
    }

    /// This request resuming the decrypted Suspension in `resume` (ADR 0034).
    #[must_use]
    pub const fn with_resume(mut self, resume: Option<&'a std::path::Path>) -> Self {
        self.resume = resume;
        self
    }

    /// The decrypted Suspension this launch resumes, when it resumes one.
    #[must_use]
    pub const fn resume(&self) -> Option<&'a std::path::Path> {
        self.resume
    }

    /// This request with its network's egress openable after launch (see
    /// [`crate::LaunchMachineRequest::with_windowed_egress`]).
    #[must_use]
    pub const fn with_windowed(mut self, windowed: bool) -> Self {
        self.windowed = windowed;
        self
    }

    /// Whether the machine must hold a network whose egress can be opened later.
    #[must_use]
    pub const fn windowed(&self) -> bool {
        self.windowed
    }

    /// This request with the durable volume the machine must bind before the guest runs.
    #[must_use]
    pub const fn with_volume(mut self, volume: Option<&'a VolumeAttachment>) -> Self {
        self.volume = volume;
        self
    }

    /// The durable volume this launch binds, when it binds one.
    #[must_use]
    pub const fn volume(&self) -> Option<&'a VolumeAttachment> {
        self.volume
    }

    /// Opts into ephemeral writeback mode for the private overlay disk.
    #[must_use]
    pub const fn with_ephemeral_writeback(mut self, enabled: bool) -> Self {
        self.ephemeral_writeback = enabled;
        self
    }

    /// Whether the launch opted into ephemeral writeback mode for the private overlay.
    #[must_use]
    pub const fn ephemeral_writeback(&self) -> bool {
        self.ephemeral_writeback
    }

    /// Opts into transparent hugepages (`MADV_HUGEPAGE`) for guest RAM.
    #[must_use]
    pub const fn with_huge_pages(mut self, enabled: bool) -> Self {
        self.huge_pages = enabled;
        self
    }

    /// Whether the launch opted into transparent hugepages for guest RAM.
    #[must_use]
    pub const fn huge_pages(&self) -> bool {
        self.huge_pages
    }

    /// Disables opportunistic CPU bursting for dedicated CPU tier sandboxes.
    #[must_use]
    pub const fn with_dedicated_cpu(mut self, dedicated: bool) -> Self {
        self.dedicated_cpu = dedicated;
        self
    }

    /// Whether the launch requested dedicated (non-bursting) CPU enforcement.
    #[must_use]
    pub const fn dedicated_cpu(&self) -> bool {
        self.dedicated_cpu
    }

    /// Gives the machine half the fair CPU share of its allocation under contention (ADR 0092).
    #[must_use]
    pub const fn with_eco_cpu(mut self, eco: bool) -> Self {
        self.eco_cpu = eco;
        self
    }

    /// Whether the launch requested the reduced fair CPU share.
    #[must_use]
    pub const fn eco_cpu(&self) -> bool {
        self.eco_cpu
    }

    #[must_use]
    pub const fn operation_id(&self) -> &OperationId {
        self.operation_id
    }

    #[must_use]
    pub const fn instance_id(&self) -> &InstanceId {
        self.instance_id
    }

    #[must_use]
    pub const fn workload(&self) -> &WorkloadIdentity {
        self.workload
    }

    #[must_use]
    pub const fn prepared(&self) -> &P {
        self.prepared
    }

    #[must_use]
    pub const fn shape(&self) -> &MachineShape {
        self.shape
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LaunchTimes {
    admitted: u64,
    launched: u64,
    ready: u64,
}

impl LaunchTimes {
    #[must_use]
    pub const fn new(admitted_at_ns: u64, launched_at_ns: u64, ready_at_ns: u64) -> Self {
        Self {
            admitted: admitted_at_ns,
            launched: launched_at_ns,
            ready: ready_at_ns,
        }
    }

    pub(crate) const fn values(self) -> [u64; 3] {
        [self.admitted, self.launched, self.ready]
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaunchObservation {
    operation_id: OperationId,
    instance_id: InstanceId,
    workload: WorkloadIdentity,
    backend: BackendKind,
    isolation: IsolationClass,
    preparation: PreparationClass,
    digest_binding: DigestBinding,
    effective_shape: EffectiveShape,
    effective_network: EffectiveNetwork,
    times: LaunchTimes,
}

pub(crate) struct LaunchObservationParts {
    pub(crate) operation_id: OperationId,
    pub(crate) instance_id: InstanceId,
    pub(crate) workload: WorkloadIdentity,
    pub(crate) backend: BackendKind,
    pub(crate) isolation: IsolationClass,
    pub(crate) preparation: PreparationClass,
    pub(crate) digest_binding: DigestBinding,
    pub(crate) effective_shape: EffectiveShape,
    pub(crate) effective_network: EffectiveNetwork,
    pub(crate) times: LaunchTimes,
}

impl LaunchObservation {
    #[allow(clippy::too_many_arguments)]
    #[must_use]
    pub const fn new(
        operation_id: OperationId,
        instance_id: InstanceId,
        workload: WorkloadIdentity,
        backend: BackendKind,
        isolation: IsolationClass,
        preparation: PreparationClass,
        digest_binding: DigestBinding,
        effective_shape: EffectiveShape,
        effective_network: EffectiveNetwork,
        times: LaunchTimes,
    ) -> Self {
        Self {
            operation_id,
            instance_id,
            workload,
            backend,
            isolation,
            preparation,
            digest_binding,
            effective_shape,
            effective_network,
            times,
        }
    }

    pub(crate) fn into_parts(self) -> LaunchObservationParts {
        LaunchObservationParts {
            operation_id: self.operation_id,
            instance_id: self.instance_id,
            workload: self.workload,
            backend: self.backend,
            isolation: self.isolation,
            preparation: self.preparation,
            digest_binding: self.digest_binding,
            effective_shape: self.effective_shape,
            effective_network: self.effective_network,
            times: self.times,
        }
    }
}
