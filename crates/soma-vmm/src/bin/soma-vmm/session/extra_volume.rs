//! Worker-side admission of live extra data-volume attach/detach requests over `SCM_RIGHTS`.

use std::{
    fs::File,
    os::fd::{AsFd as _, OwnedFd},
};

use soma_jail::verify_received_data_volume;
use soma_vmm::{InstanceId, Machine, control::Reply, sandbox::ExtraVolumeChange};

use crate::channel::Channel;

pub(super) fn reply_attach(
    machine: &mut Machine,
    control: &Channel,
    instance: InstanceId,
    slot: u8,
    read_only: bool,
    mut descriptors: Vec<OwnedFd>,
) {
    let Some(fd) = descriptors.pop() else {
        control.send(&Reply::Rejected("missing extra volume descriptor").encode());
        return;
    };
    if !descriptors.is_empty() {
        control.send(&Reply::Rejected("unexpected extra volume descriptors").encode());
        return;
    }
    if verify_received_data_volume(fd.as_fd()).is_err() {
        control.send(&Reply::Rejected("invalid extra volume descriptor").encode());
        return;
    }
    let change = ExtraVolumeChange::Attach {
        slot,
        file: File::from(fd),
        read_only,
    };
    match machine.change_extra_volume(instance, change) {
        Ok(status) => control.send(&Reply::ExtraVolume(instance, slot, status).encode()),
        Err(failure) => control.send(&Reply::Failure(&failure).encode()),
    }
}

pub(super) fn reply_detach(
    machine: &mut Machine,
    control: &Channel,
    instance: InstanceId,
    slot: u8,
    descriptors: &[OwnedFd],
) {
    if !descriptors.is_empty() {
        control.send(&Reply::Rejected("unexpected extra volume descriptors").encode());
        return;
    }
    match machine.change_extra_volume(instance, ExtraVolumeChange::Detach { slot }) {
        Ok(status) => control.send(&Reply::ExtraVolume(instance, slot, status).encode()),
        Err(failure) => control.send(&Reply::Failure(&failure).encode()),
    }
}
