use std::fs::File;

use soma_guest::ExtraVolumeStatus;

use super::{
    Machine, State,
    fault::{instance_mismatch, lifecycle_failure},
};
use crate::{
    Failure, InstanceId,
    sandbox::{ExtraVolumeChange, InitialExtraVolume},
};

impl Machine {
    /// Changes one declared extra data-volume slot (`0..4`) of the matching running Instance.
    ///
    /// # Errors
    ///
    /// Refuses the wrong Instance or lifecycle and fails the machine on uncertainty.
    pub fn change_extra_volume(
        &mut self,
        instance: InstanceId,
        change: ExtraVolumeChange,
    ) -> Result<ExtraVolumeStatus, Failure> {
        if self.instance_id != Some(instance) {
            return Err(instance_mismatch());
        }
        if self.state != State::Ready {
            return Err(lifecycle_failure());
        }
        self.platform.change_extra_volume(change).map_err(|_| {
            self.lose();
            lifecycle_failure()
        })
    }

    /// Convenience wrapper around [`Self::change_extra_volume`] for live attach.
    ///
    /// # Errors
    ///
    /// As [`Self::change_extra_volume`].
    pub fn attach_extra_volume(
        &mut self,
        instance: InstanceId,
        slot: u8,
        file: File,
        read_only: bool,
    ) -> Result<ExtraVolumeStatus, Failure> {
        self.change_extra_volume(
            instance,
            ExtraVolumeChange::Attach {
                slot,
                file,
                read_only,
            },
        )
    }

    /// Convenience wrapper around [`Self::change_extra_volume`] for live detach.
    ///
    /// # Errors
    ///
    /// As [`Self::change_extra_volume`].
    pub fn detach_extra_volume(
        &mut self,
        instance: InstanceId,
        slot: u8,
    ) -> Result<ExtraVolumeStatus, Failure> {
        self.change_extra_volume(instance, ExtraVolumeChange::Detach { slot })
    }

    /// Attaches a batch of initial extra volumes to the matching running Instance, rolling back
    /// previously attached slots if any volume is refused or fails.
    ///
    /// # Errors
    ///
    /// Returns `(slot, Ok(status))` when `slot` returned a non-`Done` status, or `(slot, Err(failure))`
    /// when the machine session failed.
    pub fn attach_initial_extra_volumes(
        &mut self,
        instance: InstanceId,
        initial: Vec<InitialExtraVolume>,
    ) -> Result<(), (u8, Result<ExtraVolumeStatus, Failure>)> {
        let mut attached = Vec::with_capacity(initial.len());
        for volume in initial {
            let slot = volume.slot;
            match self.attach_extra_volume(instance, slot, volume.file, volume.read_only) {
                Ok(ExtraVolumeStatus::Done) => attached.push(slot),
                Ok(status) => {
                    for &prev in attached.iter().rev() {
                        if self.detach_extra_volume(instance, prev).is_err() {
                            break;
                        }
                    }
                    return Err((slot, Ok(status)));
                }
                Err(failure) => return Err((slot, Err(failure))),
            }
        }
        Ok(())
    }
}
