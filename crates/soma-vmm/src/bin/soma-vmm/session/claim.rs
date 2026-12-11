//! Worker-side admission of one `Request::Claim` packet and its `SCM_RIGHTS` descriptors.
//!
//! Every descriptor received over the control socket is verified via `fstat` against its role
//! before it can reach the parked sterile VM. A malformed descriptor table tears down the parked
//! VM immediately so a half-claimed worker can never be probed or reused.

use std::{
    fs::File,
    os::fd::{AsFd as _, OwnedFd},
};

use soma_jail::{ControlSocket, DescriptorRole, verify_received_descriptor};
use soma_vmm::{ClaimResources, Launch, Machine, control::Reply, sandbox::ActivationChannel};

use crate::channel::Channel;

pub(super) fn reply(
    machine: &mut Machine,
    control: &Channel,
    launch: Launch,
    has_network: bool,
    descriptors: Vec<OwnedFd>,
) {
    let resources = match unpack(&launch, has_network, descriptors) {
        Ok(resources) => resources,
        Err(reason) => {
            machine.abort_prepared();
            control.send(&Reply::Rejected(reason).encode());
            return;
        }
    };
    match machine.claim(launch, resources) {
        Ok(ready) => control.send(&Reply::Ready(&ready).encode()),
        Err(failure) => control.send(&Reply::Failure(&failure).encode()),
    }
}

fn unpack(
    launch: &Launch,
    has_network: bool,
    descriptors: Vec<OwnedFd>,
) -> Result<ClaimResources, &'static str> {
    let devices = launch.generation().devices();
    if has_network && !devices.network() {
        return Err("network descriptors without declared network");
    }
    let expected = usize::from(devices.writable_disk())
        + usize::from(devices.volume_capacity().is_some())
        + if has_network { 2 } else { 0 };
    if descriptors.len() != expected {
        return Err("invalid claim descriptor count");
    }
    let mut iter = descriptors.into_iter();
    let overlay = if devices.writable_disk() {
        let fd = iter.next().ok_or("missing overlay descriptor")?;
        verify_received_descriptor(fd.as_fd(), DescriptorRole::OverlayHead)
            .map_err(|_| "invalid overlay descriptor")?;
        Some(File::from(fd))
    } else {
        None
    };
    let volume = if devices.volume_capacity().is_some() {
        let fd = iter.next().ok_or("missing volume descriptor")?;
        verify_received_descriptor(fd.as_fd(), DescriptorRole::DataVolume)
            .map_err(|_| "invalid volume descriptor")?;
        Some(File::from(fd))
    } else {
        None
    };
    let network = if has_network {
        let tap = iter.next().ok_or("missing tap descriptor")?;
        verify_received_descriptor(tap.as_fd(), DescriptorRole::Tap)
            .map_err(|_| "invalid tap descriptor")?;
        let activation = iter.next().ok_or("missing activation descriptor")?;
        verify_received_descriptor(activation.as_fd(), DescriptorRole::NetworkActivation)
            .map_err(|_| "invalid activation descriptor")?;
        Some((
            File::from(tap),
            ActivationChannel::new(ControlSocket::adopt(activation)),
        ))
    } else {
        None
    };
    if iter.next().is_some() {
        return Err("unexpected claim descriptor");
    }
    Ok(ClaimResources {
        overlay,
        volume,
        network,
    })
}
