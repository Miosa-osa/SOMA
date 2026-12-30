mod ending;
mod launch_options;
mod outcomes;

pub use ending::{DestroyMachineRequest, StopMachineRequest};
pub use outcomes::{
    MachineDestroy, MachineExecution, MachineInspection, MachineLaunch, MachineStop,
};

use crate::{
    CpuTier, DirectCommand, ExecutionLimits, FileCaller, InstanceId, MachineName, OciImage,
    OperationId,
};

#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "launch request carries independent optional launch booleans"
)]
pub struct LaunchMachineRequest {
    pub(super) operation_id: OperationId,
    pub(super) instance_id: InstanceId,
    pub(super) image: OciImage,
    pub(super) shape: crate::MachineShape,
    pub(super) machine_name: Option<MachineName>,
    pub(super) volume: Option<VolumeAttachment>,
    pub(super) windowed: bool,
    pub(super) resume: Option<ResumeSource>,
    pub(super) ephemeral_writeback: bool,
    pub(super) huge_pages: bool,
    pub(super) cpu_tier: CpuTier,
    pub(super) keep_alive: bool,
    pub(super) require_prepared: bool,
}

/// The Suspension a launch resumes: which one it is, and where its members were decrypted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ResumeSource {
    pub(super) suspension_id: String,
    pub(super) directory: std::path::PathBuf,
}

/// The durable volume one Instance's machine binds, as the host resolved it.
///
/// The id is what the ready signal reports back to the control plane; the path is the host's
/// own, derived by the volume store from the volume this Instance owns. A caller never names a
/// file, and a launch that carries no attachment is a launch whose Generation declares no
/// volume: a machine that declares one refuses to run without it rather than serve an empty
/// disk where the data belongs.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct VolumeAttachment {
    /// The volume identity, as the launch receipt reports it.
    pub id: [u8; 16],
    /// The host's path to the volume file.
    pub path: std::path::PathBuf,
}

impl VolumeAttachment {
    /// One attachment, as the volume store answered for this Instance.
    #[must_use]
    pub fn new(id: [u8; 16], path: impl Into<std::path::PathBuf>) -> Self {
        Self {
            id,
            path: path.into(),
        }
    }
}

impl LaunchMachineRequest {
    #[must_use]
    pub const fn new(
        operation_id: OperationId,
        instance_id: InstanceId,
        image: OciImage,
        shape: crate::MachineShape,
    ) -> Self {
        Self {
            operation_id,
            instance_id,
            image,
            shape,
            machine_name: None,
            volume: None,
            windowed: false,
            resume: None,
            ephemeral_writeback: false,
            huge_pages: false,
            cpu_tier: CpuTier::Shared,
            keep_alive: false,
            require_prepared: false,
        }
    }

    /// The Instance this launch creates.
    #[must_use]
    pub const fn instance_id(&self) -> &InstanceId {
        &self.instance_id
    }

    /// This request resuming the Suspension `suspension_id`, decrypted into `directory` (ADR 0034).
    ///
    /// The machine is restored from that directory's members instead of from its Generation's
    /// snapshot; the Generation still names the artifacts, the shape and the contract, and a
    /// backend that cannot restore one refuses the launch. The identity is part of what the
    /// launch is recorded as, so a repeat that names another Suspension is another request.
    #[must_use]
    pub fn with_resume(
        mut self,
        suspension_id: impl Into<String>,
        directory: impl Into<std::path::PathBuf>,
    ) -> Self {
        self.resume = Some(ResumeSource {
            suspension_id: suspension_id.into(),
            directory: directory.into(),
        });
        self
    }

    /// The decrypted Suspension this launch resumes, when it resumes one.
    #[must_use]
    pub fn resume(&self) -> Option<&std::path::Path> {
        self.resume
            .as_ref()
            .map(|resume| resume.directory.as_path())
    }

    /// This request with a network whose egress can be opened and closed after launch.
    ///
    /// Only meaningful with a denied network: the machine holds a broker bundle that starts
    /// denying everything, so a later window has something to change. A backend that cannot hold
    /// one refuses the launch; it never serves the request as an ungated machine.
    #[must_use]
    pub const fn with_windowed_egress(mut self) -> Self {
        self.windowed = true;
        self
    }

    /// Whether the launch asked for a network whose egress can be opened later.
    #[must_use]
    pub const fn windowed_egress(&self) -> bool {
        self.windowed
    }

    /// This request with the durable volume the Instance's machine must bind.
    #[must_use]
    pub fn with_volume(mut self, volume: VolumeAttachment) -> Self {
        self.volume = Some(volume);
        self
    }

    /// The durable volume this launch binds, when it binds one.
    #[must_use]
    pub const fn volume(&self) -> Option<&VolumeAttachment> {
        self.volume.as_ref()
    }

    #[must_use]
    pub fn with_name(mut self, machine_name: MachineName) -> Self {
        self.machine_name = Some(machine_name);
        self
    }

    /// The optional metadata name the launch carries.
    #[must_use]
    pub const fn machine_name(&self) -> Option<&MachineName> {
        self.machine_name.as_ref()
    }

    /// Opts into ephemeral writeback mode for the private overlay disk only.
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

    /// Opts into transparent hugepages (`MADV_HUGEPAGE`) for guest RAM on dedicated compute VMs.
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

    /// Sets the CPU scheduling tier (`shared`, `dedicated`, or `eco`).
    #[must_use]
    pub const fn with_cpu_tier(mut self, cpu_tier: CpuTier) -> Self {
        self.cpu_tier = cpu_tier;
        self
    }

    /// The CPU scheduling tier requested for this launch.
    #[must_use]
    pub const fn cpu_tier(&self) -> CpuTier {
        self.cpu_tier
    }

    /// Whether the launch requested dedicated (non-bursting) CPU enforcement.
    #[must_use]
    pub const fn dedicated_cpu(&self) -> bool {
        self.cpu_tier.is_dedicated()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExecuteMachineRequest {
    pub(super) operation_id: OperationId,
    pub(super) instance_id: InstanceId,
    pub(super) command: DirectCommand,
    pub(super) limits: ExecutionLimits,
    pub(super) caller: Option<FileCaller>,
}

impl ExecuteMachineRequest {
    #[must_use]
    pub const fn new(
        operation_id: OperationId,
        instance_id: InstanceId,
        command: DirectCommand,
        limits: ExecutionLimits,
    ) -> Self {
        Self {
            operation_id,
            instance_id,
            command,
            limits,
            caller: None,
        }
    }

    /// This request, given up if it has to wait for its Instance and `caller` goes away meanwhile.
    ///
    /// It then fails with [`BackendFailureKind::MachineBusy`](crate::BackendFailureKind::MachineBusy)
    /// and the command never runs. One that has started runs to its end.
    #[must_use]
    pub fn asked_by(mut self, caller: Option<FileCaller>) -> Self {
        self.caller = caller;
        self
    }

    /// Who the command is given up for when it has to wait: see [`Self::asked_by`].
    #[must_use]
    pub const fn caller(&self) -> Option<&FileCaller> {
        self.caller.as_ref()
    }

    /// The command this request asks the instance to run.
    #[must_use]
    pub const fn command(&self) -> &DirectCommand {
        &self.command
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InspectMachineRequest {
    pub(super) operation_id: OperationId,
    pub(super) instance_id: InstanceId,
}

impl InspectMachineRequest {
    #[must_use]
    pub const fn new(operation_id: OperationId, instance_id: InstanceId) -> Self {
        Self {
            operation_id,
            instance_id,
        }
    }

    /// The Instance this inspect reads.
    #[must_use]
    pub const fn instance_id(&self) -> &InstanceId {
        &self.instance_id
    }
}
