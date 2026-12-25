//! The body of a sandbox thread that restores a machine before any Instance exists.
//!
//! A restore pays for mapping the captured memory, creating the VM, restoring the vCPU and the
//! seven device models, routing interrupts, and starting the event loop. None of that work
//! depends on which Instance the machine will serve, so all of it can be paid before a request
//! arrives. What remains on the request path is the private disk head, the context identifier,
//! and the leased frame path, which are the authorities that belong to one Instance.
//!
//! The machine cannot be moved between threads: a running vCPU holds a process-wide handler
//! guard that is not `Send`, so the type that contains it is not `Send` either. A prepared
//! worker is therefore a parked thread that already owns its machine and waits for an
//! assignment, rather than a machine object handed from a builder thread to a request thread.
//! That is also the shape a worker process eventually takes, so nothing moves when it does.

use std::fs::File;
use std::sync::mpsc::{Receiver, Sender};

use soma_guest::{HostLaunchMaterial, SecretFile};
use soma_kvm::DeviceSet;
use soma_kvm::x86_64::{Hypervisor, SnapshotObjects, Sterile, SterileRequest, restore_sterile};

use super::session::{Request, Response, SessionError};
use super::source::Network;
use super::worker::{LaunchInputs, drive_restored, report};

/// What one prepared worker restores, and deliberately nothing more.
///
/// It names the immutable artifacts and the size the private head will have. It does not name a
/// head, an Instance, an operation, a context identifier, a frame path, a secret, or any launch
/// material, because a worker holding any of those before it is claimed would not be sterile.
pub struct SterileSpec {
    /// The published snapshot, as the handles this machine reads it through.
    pub objects: SnapshotObjects,
    /// Where this machine's `/dev/kvm` handle comes from.
    pub hypervisor: Hypervisor,
    /// The immutable root every Instance of this Generation shares.
    pub root: File,
    /// The capacity the private head will have once one is attached, absent on a machine that
    /// declared no writable storage and therefore has no overlay device to attach one to.
    pub overlay_capacity_bytes: Option<u64>,
    /// Guest RAM in bytes.
    pub memory_bytes: u64,
    /// The vCPU count the Generation declared, which the snapshot must agree with.
    pub vcpus: u16,
    /// The machine contract the Generation was built under, which the snapshot must agree with.
    pub contract: soma_kvm::MachineContract,
    /// The optional devices this machine is built with.
    pub devices: DeviceSet,
    /// The certified capacity of the Generation's durable volume slot.
    pub volume_capacity_bytes: Option<u64>,
    /// The resizable region the Generation declared, which restore attaches empty.
    pub hotplug: Option<soma_kvm::memory_layout::HotplugRegion>,
    /// Opt-in transparent hugepages (`MADV_HUGEPAGE`) for guest RAM and hotplug memory.
    pub huge_pages: bool,
}

/// How the assignment obtained its durable volume.
pub enum AssignmentVolume {
    /// The volume store certified the path for the unsealed runtime.
    CertifiedPath(soma::VolumeAttachment),
    /// The sealed worker received the certified file from the machine host.
    Descriptor(File),
}

/// The fresh per-Instance authority a claim transfers into one prepared worker, exactly once.
pub struct Assignment {
    /// This Instance's private writable head, absent on a machine built with no overlay device.
    pub overlay: Option<File>,
    /// This Instance's durable volume, absent on a machine whose Generation declares none.
    pub volume: Option<AssignmentVolume>,
    /// The Generation the launch material is bound to.
    pub generation: [u8; 32],
    /// The Instance identity.
    pub instance: [u8; 16],
    /// The Launch operation.
    pub operation: [u8; 16],
    /// The vsock context identifier this Instance is assigned.
    pub guest_cid: u32,
    /// The network this Instance was given: the launch values, the leased frame path the machine
    /// attaches, and what the repaired session must mint before traffic may flow.
    pub network: Network,
    /// The secrets this one Instance is launched with.
    pub secrets: Vec<SecretFile>,
    /// Opt-in writeback mode for the ephemeral private overlay disk only.
    pub ephemeral_writeback: bool,
}

/// Restores one sterile machine, parks until it is assigned, then serves it to its end.
///
/// Every path that does not reach an assignment drops the machine, which releases the VM, the
/// mapping, and every descriptor it owns. A sterile worker is single use: it is never returned
/// to the pool once this function has taken an assignment from the channel.
pub fn serve(spec: SterileSpec, requests: &Receiver<Request>, responses: &Sender<Response>) {
    let SterileSpec {
        objects,
        hypervisor,
        root,
        overlay_capacity_bytes,
        memory_bytes,
        vcpus,
        contract,
        devices,
        volume_capacity_bytes,
        hotplug,
        huge_pages,
    } = spec;
    let sterile = restore_sterile(SterileRequest {
        objects,
        hypervisor,
        root,
        overlay_capacity_bytes,
        memory_bytes,
        vcpus,
        contract,
        devices,
        // Re-hashing every byte of the memory object is the installation and audit boundary,
        // not the preparation path.
        verify_artifacts: false,
        hotplug,
        volume_capacity_bytes,
        huge_pages,
    });
    let sterile = match sterile {
        Ok(sterile) => sterile,
        Err(error) => {
            eprintln!("soma-vmm: sterile snapshot restore failed: {error}");
            let _ignored = responses.send(Response::Failed(SessionError::Create));
            return;
        }
    };
    // Announcing readiness to be claimed is the last thing that happens before the park. A
    // closed channel here means the pool went away while the machine was being built, so the
    // machine is dropped rather than left parked with no owner.
    if responses.send(Response::Prepared).is_err() {
        return;
    }

    // Anything other than an assignment ends the worker. A closed channel is the ordinary end:
    // the pool was dropped, or a claim was abandoned before it transferred authority.
    let Ok(Request::Assign(assignment)) = requests.recv() else {
        return;
    };
    assign(sterile, *assignment, requests, responses);
}

/// Gives one sterile machine its Instance authority and drives it to the end of its life.
fn assign(
    sterile: Sterile,
    assignment: Assignment,
    requests: &Receiver<Request>,
    responses: &Sender<Response>,
) {
    let Assignment {
        overlay,
        volume,
        generation,
        instance,
        operation,
        guest_cid,
        network,
        secrets,
        ephemeral_writeback,
    } = assignment;
    let Network {
        launch,
        attachment,
        activation,
    } = network;
    let Ok(material) = HostLaunchMaterial::generate(generation, instance, operation, launch) else {
        let _ignored = responses.send(Response::Failed(SessionError::Create));
        return;
    };
    // `assign` consumes the sterile machine and validates the head shape and the context
    // identifier before it commits any device mutation, so a refusal destroys the worker here
    // rather than returning a half-assigned one to anybody. The leased frame path is installed
    // in the same step, because it is this Instance's authority and not the pool's: a prepared
    // machine that already held a TAP would be holding one tenant's network.
    let data = match volume.map(|volume| match volume {
        AssignmentVolume::CertifiedPath(attachment) => super::volume::open(&attachment.path),
        AssignmentVolume::Descriptor(file) => Ok(file),
    }) {
        Some(Ok(file)) => Some(file),
        Some(Err(_)) => {
            let _ignored = responses.send(Response::Failed(SessionError::Create));
            return;
        }
        None => None,
    };
    // A head is a fresh inode: its pages are shared with the Generation's template but not
    // resident in it, so the guest's first read faults every page it touches in. Recording which
    // ranges those were is what lets the next head for this Generation be warmed while it is
    // prepared, instead of while a guest waits.
    let reads = soma_kvm::head_reads::recording();
    let Ok(mut restored) = sterile.assign_with_writeback(
        overlay,
        data,
        guest_cid,
        attachment,
        Some(std::sync::Arc::clone(&reads)),
        ephemeral_writeback,
    ) else {
        let _ignored = responses.send(Response::Failed(SessionError::Create));
        return;
    };
    let inputs = LaunchInputs {
        material,
        secrets: &secrets,
        // A machine assigned out of the sterile pool is not yet read into a Suspension on Suspend, so
        // it refuses one with nothing sent rather than parking a guest nobody saves.
        suspendable: false,
    };
    let outcome = drive_restored(
        &mut restored,
        inputs,
        (instance, operation, activation),
        requests,
        responses,
        &reads,
    );
    report(restored.machine, &outcome, responses, instance);
}
