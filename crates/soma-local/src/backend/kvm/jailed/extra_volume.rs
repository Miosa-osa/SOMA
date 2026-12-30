//! Jailed worker control exchange for live extra data-volume attach and detach.

use std::os::fd::AsFd as _;

use soma::BackendFailureKind;
use soma_guest::ExtraVolumeStatus;
use soma_vmm::{
    control::{Outcome, Request},
    sandbox::{ExtraVolumeChange, ceiling},
};

use super::{Jailed, WORKER_SLACK};

impl Jailed {
    pub(in crate::backend::kvm) fn change_extra_volume(
        &mut self,
        change: ExtraVolumeChange,
    ) -> Result<ExtraVolumeStatus, BackendFailureKind> {
        if !self.is_usable() {
            return Err(BackendFailureKind::Unavailable);
        }
        let target_slot = change.slot();
        let within = ceiling::WORKSPACE + WORKER_SLACK;
        let reply = match change {
            ExtraVolumeChange::Detach { slot } => self.control.ask(
                &Request::DetachExtraVolume {
                    instance: self.instance,
                    slot,
                },
                within,
            ),
            ExtraVolumeChange::Attach {
                slot,
                file,
                read_only,
            } => self.control.ask_with_files(
                &Request::AttachExtraVolume {
                    instance: self.instance,
                    slot,
                    read_only,
                },
                &[file.as_fd()],
                within,
            ),
        };
        match reply {
            Ok(Outcome::ExtraVolume(instance, slot, status))
                if instance == self.instance && slot == target_slot =>
            {
                Ok(status)
            }
            Ok(Outcome::Rejected(_)) => Ok(ExtraVolumeStatus::Unsupported),
            _ => Err(self.poison(BackendFailureKind::GuestFailure)),
        }
    }
}
