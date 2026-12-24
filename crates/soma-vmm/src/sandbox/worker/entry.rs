//! The thread entry point: one boot, one machine, and the path it takes to Ready.

use std::fs::File;
use std::sync::mpsc::{Receiver, Sender};

use soma_guest::HostLaunchMaterial;
use soma_kvm::x86_64::{
    NetworkAttachment, RestoreRequest, SandboxConfig, SandboxMachine, SuspendAdmission, restore,
};

use super::super::pending::PendingActivation;
use super::super::session::{Request, Response, SessionError};
use super::super::source::{Boot, Source};
use super::drive::{drive_checkpoint, drive_cold, drive_restored};
use super::finish::{Ending, report};
use super::inputs::LaunchInputs;
use super::suspend::{self, SuspendDisks};

mod recovery;

use recovery::{matches_recovery_source, recover};

/// Owns one machine for its whole life and answers requests about it.
pub fn serve(boot: Boot, requests: &Receiver<Request>, responses: &Sender<Response>) {
    let Some(material) = admitted_material(&boot) else {
        let _ignored = responses.send(Response::Failed(SessionError::Create));
        return;
    };
    let Boot {
        source,
        generation,
        instance,
        operation,
        guest_cid,
        network,
        secrets,
    } = boot;
    let attachment = network.attachment;
    let activation = network.activation;

    match source {
        Source::ResidentCheckpoint(request) | Source::CheckpointFork(request) => {
            recover(
                *request,
                material,
                (instance, operation),
                (attachment, activation),
                requests,
                responses,
            );
        }
        Source::ColdBoot(config) => {
            serve_cold(
                config,
                LaunchInputs {
                    material,
                    secrets: &secrets,
                    suspendable: false,
                },
                (instance, attachment, activation),
                requests,
                responses,
            );
        }
        Source::Restore {
            objects,
            hypervisor,
            disks,
            volume,
            devices,
            memory_bytes,
            vcpus,
            contract,
            hotplug,
            ephemeral_writeback,
            huge_pages,
        } => {
            serve_restore(
                RestoreArgs {
                    objects,
                    hypervisor,
                    disks,
                    volume,
                    devices,
                    guest_cid,
                    memory_bytes,
                    vcpus,
                    contract,
                    hotplug,
                    ephemeral_writeback,
                    huge_pages,
                    generation,
                    instance,
                    operation,
                },
                LaunchInputs {
                    material,
                    secrets: &secrets,
                    suspendable: true,
                },
                (attachment, activation),
                requests,
                responses,
            );
        }
    }
}

struct RestoreArgs {
    objects: soma_kvm::x86_64::SnapshotObjects,
    hypervisor: soma_kvm::x86_64::Hypervisor,
    disks: soma_kvm::x86_64::SandboxDisks,
    volume: Option<soma::VolumeAttachment>,
    devices: soma_kvm::DeviceSet,
    guest_cid: u32,
    memory_bytes: u64,
    vcpus: u16,
    contract: soma_kvm::contract::MachineContract,
    hotplug: Option<soma_kvm::memory_layout::HotplugRegion>,
    ephemeral_writeback: bool,
    huge_pages: bool,
    generation: [u8; 32],
    instance: [u8; 16],
    operation: [u8; 16],
}

fn serve_restore(
    args: RestoreArgs,
    inputs: LaunchInputs<'_>,
    network: (Option<NetworkAttachment>, Option<PendingActivation>),
    requests: &Receiver<Request>,
    responses: &Sender<Response>,
) {
    let (attachment, activation) = network;
    // The volume is opened from the path the store certified, and a file that cannot be
    // opened refuses the launch rather than serving an empty disk.
    let Ok(data) = open_volume(args.volume.as_ref()) else {
        let _ignored = responses.send(Response::Failed(SessionError::Create));
        return;
    };
    let reads = soma_kvm::head_reads::recording();
    // A suspension reads the root and the already unlinked head, which the restore takes.
    let Ok(suspend_disks) = duplicate(&args.disks) else {
        let _ignored = responses.send(Response::Failed(SessionError::Create));
        return;
    };
    let restored = restore(RestoreRequest {
        objects: args.objects,
        hypervisor: args.hypervisor,
        disks: args.disks,
        volume: data,
        devices: args.devices,
        guest_cid: args.guest_cid,
        memory_bytes: args.memory_bytes,
        vcpus: args.vcpus,
        contract: args.contract,
        verify_artifacts: false,
        hotplug: args.hotplug,
        network: attachment,
        reads: Some(std::sync::Arc::clone(&reads)),
        ephemeral_writeback: args.ephemeral_writeback,
        huge_pages: args.huge_pages,
    });
    let Ok(mut restored) = restored else {
        let _ignored = responses.send(Response::Failed(SessionError::Create));
        return;
    };
    let outcome = drive_restored(
        &mut restored,
        inputs,
        (args.instance, args.operation, activation),
        requests,
        responses,
        &reads,
    );
    if let Ok(Ending::Suspended(target, admission)) = &outcome {
        let read = (suspend_disks, args.generation, args.contract);
        let target = (&**target, *admission);
        answer_suspension(&mut restored.machine, target, read, responses);
    }
    report(restored.machine, &outcome, responses, args.instance);
}

fn admitted_material(boot: &Boot) -> Option<HostLaunchMaterial> {
    if !matches_recovery_source(boot) {
        return None;
    }
    HostLaunchMaterial::generate(
        boot.generation,
        boot.instance,
        boot.operation,
        boot.network.launch,
    )
    .ok()
}

fn serve_cold(
    config: SandboxConfig,
    inputs: LaunchInputs<'_>,
    network: (
        [u8; 16],
        Option<NetworkAttachment>,
        Option<PendingActivation>,
    ),
    requests: &Receiver<Request>,
    responses: &Sender<Response>,
) {
    let (instance, attachment, activation) = network;
    let Ok(mut sandbox) = SandboxMachine::create(config) else {
        let _ignored = responses.send(Response::Failed(SessionError::Create));
        return;
    };
    // The frame path is attached before the vCPU runs, so the device thread can watch it
    // from its first wakeup. The link stays down until the assignment is activated.
    if let Some(attachment) = attachment {
        sandbox.attach_network(attachment);
    }
    // The machine is finished on every path out of here, including a failed boot, so no
    // descriptor or thread outlives the sandbox that owned it.
    let outcome = drive_cold(&mut sandbox, inputs, activation, requests, responses);
    report(sandbox, &outcome, responses, instance);
}

/// Duplicates the two descriptors a suspension reads before the restore takes the originals.
fn duplicate(disks: &soma_kvm::x86_64::SandboxDisks) -> std::io::Result<SuspendDisks> {
    Ok(SuspendDisks {
        root: disks.root.try_clone()?,
        overlay: disks.overlay.as_ref().map(File::try_clone).transpose()?,
    })
}

/// Reads a suspended machine into its target and answers the owner with the result.
fn answer_suspension(
    machine: &mut SandboxMachine,
    target: (&super::super::session::SuspendTarget, SuspendAdmission),
    read: (SuspendDisks, [u8; 32], soma_kvm::contract::MachineContract),
    responses: &Sender<Response>,
) {
    let (mut disks, generation, contract) = read;
    let answer = match suspend::read(machine, &mut disks, target, generation, contract) {
        Ok(captured) => Response::Suspended(Box::new(captured)),
        Err(error) => Response::Failed(error),
    };
    let _ignored = responses.send(answer);
}

/// Opens the certified volume, if the Instance has one; a file that cannot be opened is an error.
fn open_volume(volume: Option<&soma::VolumeAttachment>) -> std::io::Result<Option<File>> {
    volume
        .map(|attachment| super::super::volume::open(&attachment.path))
        .transpose()
}

#[cfg(test)]
#[path = "entry/tests.rs"]
mod tests;
