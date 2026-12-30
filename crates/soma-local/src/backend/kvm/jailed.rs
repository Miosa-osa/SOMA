//! One machine held by a jailed worker, addressed by the broker that built it.
//!
//! This is the other half of the split. The broker keeps the socket, the Generation store, the
//! head directory, and the Instance registry; the machine keeps nothing but the descriptors it
//! was handed, inside its own user, mount, PID, network, IPC, UTS, and cgroup namespaces, under
//! a seccomp filter that kills every syscall a server needs.
//!
//! The handle below is what the resident lifecycle holds in place of an in-process session, and
//! it answers the same three questions: run this command, is it still usable, and release it.

mod anchors;
mod build;
pub(super) mod capture;
mod checkpoint;
mod command;
mod control;
mod file;
mod launch;
mod memory;
mod outcome;
mod pause;
mod primed;
mod primed_build;
mod pty;
mod release;
mod restore_inputs;
mod workspace;

#[cfg(test)]
pub(super) use build::cgroup_limits;
#[cfg(test)]
pub(super) use primed::needs_cpu_share_update;

use std::{fs::File, time::Duration};

use soma::{BackendFailureKind, InstanceId};
use soma_guest::LaunchNetwork;
use soma_jail::{JailHandle, ProbeReport};
use soma_vmm::control::{Outcome, Request};
use soma_vmm::sandbox::{ActivationChannel, PendingActivation, ceiling};
use soma_vmm::{
    ContractVersion, DeclaredDevices, DiskBytes, Generation, GenerationId, HotplugBytes,
    InstanceId as VmmInstanceId, Launch, MachineSpec, MemoryBytes, OperationId, VcpuCount,
};

pub(super) use anchors::Anchors;
#[cfg(test)]
pub(super) use command::supervised_ceiling;
pub(super) use primed::PrimedJailed;
#[cfg(test)]
pub(super) use release::Left;
pub(super) use release::{leaf_of, leave, take_left};

use super::host::{self, CONTROL_CEILING};
use super::identity::{fresh16, instance_bytes};
use super::network::Egress;
use super::prepared::PreparedGeneration;

/// How long the worker has to attest its own containment before it is considered lost.
pub(super) const ATTESTATION_CEILING: Duration = Duration::from_secs(30);
/// How long a launch has to reach an authenticated Ready inside the jail.
const LAUNCH_CEILING: Duration = Duration::from_secs(180);
/// How much longer than the worker the supervisor waits, so a worker that gives its session up says
/// so itself.
const WORKER_SLACK: Duration = Duration::from_secs(15);
/// How long a release has to finish and prove it.
const STOP_CEILING: Duration = ceiling::STOP.saturating_add(WORKER_SLACK);
/// How long the reconciliation of a jail may take before it is reported as incomplete.
const RECONCILE_CEILING: Duration = Duration::from_secs(10);
// The caller of a machine host waits longer than the host waits for its worker.
const _: () = assert!(
    STOP_CEILING.as_secs() + RECONCILE_CEILING.as_secs() < host::STOP_CEILING.as_secs()
        && ceiling::PAUSE.as_secs() + WORKER_SLACK.as_secs() < CONTROL_CEILING.as_secs()
        && ceiling::WORKSPACE.as_secs() + WORKER_SLACK.as_secs()
            < host::WORKSPACE_CEILING.as_secs()
        && ceiling::MEMORY.as_secs() + WORKER_SLACK.as_secs() < CONTROL_CEILING.as_secs(),
    "a caller must not give a machine host up while it waits for its worker"
);
/// Bytes in one mebibyte.
const MIB: u64 = 1024 * 1024;

/// One machine, held inside a jail this broker built.
pub(super) struct Jailed {
    handle: Option<JailHandle>,
    pub(super) control: control::Control,
    pub(super) instance: VmmInstanceId,
    /// The attestation the worker sent before it served anything, kept so that a later
    /// question about this machine's containment is answered by what it proved rather than by
    /// what its broker assumed.
    attestation: ProbeReport,
    /// The volume a fork copied for this machine, destroyed with the machine until the launch is
    /// answered. A field is dropped after [`Drop::drop`] has torn the jail down, and the store
    /// refuses the destroy while the worker still holds the disk.
    clone: Option<super::jailed_volume::NewClone>,
    /// Set once an exchange ended without a certain answer.
    pub(super) poisoned: bool,
    /// What a release left behind when it could not prove the jail gone, for the next one.
    unproven: Option<release::Unproven>,
    #[cfg(test)]
    test_pid: Option<i32>,
    #[cfg(test)]
    pub(in crate::backend::kvm) test_worker_alive: bool,
}

/// Everything one jailed launch is built from.
pub(super) struct Launching<'a> {
    pub(super) prepared: &'a PreparedGeneration,
    pub(super) instance: &'a InstanceId,
    pub(super) operation: &'a soma::OperationId,
    pub(super) instance_bytes: [u8; 16],
    pub(super) generation_bytes: [u8; 32],
    pub(super) vcpus: u16,
    pub(super) memory_mib: u64,
    pub(super) disk_mib: u64,
    pub(super) checkpoint: Option<(&'a InstanceId, &'a soma::OperationId)>,
    pub(super) volume: Option<&'a soma::VolumeAttachment>,
    pub(super) tuning: super::lifecycle::LaunchTuning,
}

/// The network identity bound by the supervisor to an already claimed TAP.
pub(super) struct NetworkLaunch<'a> {
    pub(super) launch: LaunchNetwork,
    pub(super) pending: PendingActivation,
    pub(super) operation: [u8; 16],
    pub(super) vnet_hdr: bool,
    pub(super) egress: &'a mut Egress,
}

impl Jailed {
    /// Builds the jail, hands it the machine's descriptors, and returns once it is Ready.
    ///
    /// Every failure reconciles the jail, which kills and reaps the worker and removes its
    /// cgroup leaf and its empty root, and the private head goes with the worker because nothing
    /// on the filesystem ever named it. A reconciliation that could not prove that leaves the
    /// leaf's name for the machine host's record ([`take_left`]).
    ///
    /// # Errors
    ///
    /// Returns the typed refusal of the launch.
    pub(super) fn launch(
        anchors: &Anchors,
        launching: &Launching<'_>,
        network: Option<(File, NetworkLaunch<'_>)>,
    ) -> Result<Self, BackendFailureKind> {
        let devices = launching.prepared.manifest.device_set();
        if network.is_some() && !devices.net() {
            return Err(BackendFailureKind::WorkloadRejected);
        }
        let (tap, activation) = network.map_or((None, None), |(tap, activation)| {
            (Some(tap), Some(activation))
        });
        let checkpoint = launching
            .checkpoint
            .map(|(source, checkpoint)| {
                super::checkpoint::restore_artifacts(source, &launching.prepared.id, checkpoint)
                    .map_err(super::checkpoint::refused)
            })
            .transpose()?;
        if let Some(artifacts) = checkpoint.as_ref() {
            use soma_kvm::contract::MachineContract;
            use soma_kvm::snapshot::compatibility::Incompatibility;
            use soma_kvm::x86_64::{SnapshotError, check_checkpoint_cpu};

            let manifest = &launching.prepared.manifest;
            let contract = MachineContract::require(manifest.machine_contract.version)
                .map_err(|_| BackendFailureKind::WorkloadRejected)?;
            check_checkpoint_cpu(artifacts.cpu_template, contract, manifest.shape.vcpu_count)
                .map_err(|error| {
                    anchors.record(
                        launching.instance.as_str(),
                        &format!("checkpoint CPU preflight refused: {error}"),
                    );
                    match error {
                        SnapshotError::Incompatible(Incompatibility::CpuTemplate { .. }) => {
                            BackendFailureKind::CheckpointIncompatible
                        }
                        _ => BackendFailureKind::Unavailable,
                    }
                })?;
        }
        let mut recovery_volume = checkpoint
            .as_ref()
            .and_then(|artifacts| artifacts.volume.as_ref())
            .map(|receipt| super::jailed_volume::recover(launching, receipt))
            .transpose()?;
        let (volume, volume_bytes) = super::jailed_volume::open(
            launching,
            recovery_volume.as_ref().map(|volume| &volume.attachment),
        )?;
        let spec = build::spec(launching, volume_bytes, tap.is_some())?;
        let opened = build::open(anchors, launching, checkpoint, volume, tap)?;
        let handle =
            soma_jail::launch(&spec, &anchors.host, opened.resources).map_err(|error| {
                anchors.record(
                    launching.instance.as_str(),
                    &format!("jail launch refused: {error}"),
                );
                BackendFailureKind::IsolationFailure
            })?;
        let mut jailed = Self {
            handle: Some(handle),
            control: control::Control::adopt(opened.control),
            instance: VmmInstanceId::new(launching.instance_bytes)
                .map_err(|_| BackendFailureKind::WorkloadRejected)?,
            attestation: outcome::UNATTESTED,
            clone: None,
            poisoned: false,
            unproven: None,
            #[cfg(test)]
            test_pid: None,
            #[cfg(test)]
            test_worker_alive: true,
        };
        jailed.attestation = jailed.admit(anchors, launching.instance)?;
        let mut declared = DeclaredDevices::new(devices.overlay(), devices.net());
        if let Some(capacity) = volume_bytes {
            declared = declared.with_volume_capacity(capacity);
        }
        let activation = match (opened.activation, activation) {
            (None, None) => None,
            (Some(channel), Some(network)) => Some((ActivationChannel::new(channel), network)),
            _ => return Err(BackendFailureKind::IsolationFailure),
        };
        jailed.perform_launch(anchors, launching, declared, opened.recovery, activation)?;
        if let Some(workspace) = &mut recovery_volume {
            workspace.publish()?;
            jailed.clone = workspace.take_clone();
        }
        Ok(jailed)
    }

    /// A handle over a control socket whose far end a test plays, with no jail behind it.
    #[cfg(test)]
    pub(super) fn for_test(socket: soma_jail::ControlSocket) -> Self {
        Self::for_test_with_pid(socket, None)
    }

    /// A test handle reporting a synthetic host worker PID when exercising PID attribution.
    #[cfg(test)]
    pub(super) fn for_test_with_pid(socket: soma_jail::ControlSocket, pid: Option<i32>) -> Self {
        Self {
            handle: None,
            control: control::Control::adopt(socket),
            instance: VmmInstanceId::new([2; 16]).expect("instance"),
            attestation: ProbeReport {
                pid: 1,
                uid: 0,
                euid: 0,
                gid: 0,
                egid: 0,
                table_sealed: true,
                first_bad_slot: None,
                root: soma_jail::RootView {
                    entries: 0,
                    writable: false,
                    proc_visible: false,
                    sys_visible: false,
                },
            },
            clone: None,
            poisoned: false,
            unproven: None,
            test_pid: pid,
            test_worker_alive: true,
        }
    }

    /// Leaves the volume a fork copied to this machine, whose launch has been answered.
    pub(super) fn keep_clone(&mut self) {
        if let Some(clone) = self.clone.take() {
            clone.keep();
        }
    }

    /// Gives a test's machine the volume a fork copied for it.
    #[cfg(test)]
    pub(super) fn hold_clone(&mut self, clone: Option<super::jailed_volume::NewClone>) {
        self.clone = clone;
    }

    pub(super) fn poison(&mut self, kind: BackendFailureKind) -> BackendFailureKind {
        self.poisoned = true;
        kind
    }
}

impl Drop for Jailed {
    /// A dropped handle must not leave a jailed machine running, and a teardown that could not
    /// prove the jail gone must not be forgotten: its leaf is kept for the host's record.
    fn drop(&mut self) {
        if let Some(handle) = self.handle.take() {
            release::reconcile_unasked(handle);
        }
    }
}

#[cfg(test)]
mod recovery_tests;
#[cfg(test)]
mod streaming_tests;
