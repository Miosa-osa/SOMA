//! Live and initial session operations for extra data-volume slots (`0..4`, `/dev/vdd..vdg`).

use std::fs::File;

use soma_guest::{ActivationReceipt, EXTRA_VOLUME_SLOT_COUNT, ExtraVolumeStatus};

use super::session::{Activation, Request, Response};
use super::source::Boot;
use super::sterile::Assignment;
use super::{Session, SessionError, ceiling};

/// A live change to one declared extra data-volume slot (`0..4`).
pub enum ExtraVolumeChange {
    /// Unmount `/mnt/volumes/<slot>` in the guest and release the host backing file and its lock.
    Detach {
        /// Extra volume slot index (`0..4`, mapping to `/dev/vdd`..`/dev/vdg`).
        slot: u8,
    },
    /// Bind an exclusively locked data-volume backing file and mount it at `/mnt/volumes/<slot>`.
    Attach {
        /// Extra volume slot index (`0..4`, mapping to `/dev/vdd`..`/dev/vdg`).
        slot: u8,
        /// Open, locked backing file (`st_size > 0 && st_size % 4096 == 0`).
        file: File,
        /// Whether both host block device and guest mount must be read-only.
        read_only: bool,
    },
}

impl ExtraVolumeChange {
    /// The extra volume slot targeted by this change.
    #[must_use]
    pub const fn slot(&self) -> u8 {
        match self {
            Self::Detach { slot } | Self::Attach { slot, .. } => *slot,
        }
    }
}

/// One extra data-volume attachment applied immediately after a sandbox reaches Ready.
///
/// Boot-time and restore-time attachments use the exact same live-attach sequence as runtime
/// `POST /v1/volumes/attach`, guaranteeing identical read-only enforcement and rollback semantics.
pub struct InitialExtraVolume {
    /// Extra volume slot index (`0..4`).
    pub slot: u8,
    /// Open, locked backing file (`st_size > 0 && st_size % 4096 == 0`).
    pub file: File,
    /// Whether both host block device and guest mount must be read-only.
    pub read_only: bool,
}

/// Why attaching initial extra data volumes during launch or restore failed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InitialExtraVolumeError {
    /// The underlying launch or assign failed before extra volumes were attached.
    Launch(SessionError),
    /// An initial specification named an out-of-range slot (`>= 4`).
    InvalidSlot(u8),
    /// Two initial specifications targeted the same slot.
    DuplicateSlot(u8),
    /// The worker or guest refused to attach `slot` with a clean structured status.
    Refused { slot: u8, status: ExtraVolumeStatus },
    /// The session failed while attaching `slot`.
    Session { slot: u8, error: SessionError },
}

impl Session {
    /// Applies one live extra data-volume change through the worker that exclusively owns the VM.
    ///
    /// # Errors
    ///
    /// An uncertain handoff terminates the session. A paused guest is left paused and untouched.
    pub fn change_extra_volume(
        &mut self,
        change: ExtraVolumeChange,
    ) -> Result<ExtraVolumeStatus, SessionError> {
        if self.poisoned {
            return Err(SessionError::Poisoned);
        }
        if change.slot() >= EXTRA_VOLUME_SLOT_COUNT {
            return Ok(ExtraVolumeStatus::InvalidSlot);
        }
        self.settle()?;
        self.requests
            .send(Request::ExtraVolume(change))
            .map_err(|_| self.poison(SessionError::Gone))?;
        match self.await_response(ceiling::WORKSPACE) {
            Ok(Response::ExtraVolume(status)) => Ok(status),
            Ok(Response::GuestPaused) => Err(SessionError::GuestPaused),
            Ok(Response::Failed(error)) | Err(error) => Err(self.poison(error)),
            Ok(_) => Err(self.poison(SessionError::ExtraVolume)),
        }
    }

    /// Convenience wrapper around [`Self::change_extra_volume`] for live attach.
    ///
    /// # Errors
    ///
    /// As [`Self::change_extra_volume`].
    pub fn attach_extra_volume(
        &mut self,
        slot: u8,
        file: File,
        read_only: bool,
    ) -> Result<ExtraVolumeStatus, SessionError> {
        self.change_extra_volume(ExtraVolumeChange::Attach {
            slot,
            file,
            read_only,
        })
    }

    /// Convenience wrapper around [`Self::change_extra_volume`] for live detach.
    ///
    /// # Errors
    ///
    /// As [`Self::change_extra_volume`].
    pub fn detach_extra_volume(&mut self, slot: u8) -> Result<ExtraVolumeStatus, SessionError> {
        self.change_extra_volume(ExtraVolumeChange::Detach { slot })
    }

    /// Sequentially attaches `initial` extra data volumes through the live attach path, rolling
    /// back any previously attached slots if one fails.
    ///
    /// # Errors
    ///
    /// Returns [`InitialExtraVolumeError`] naming the first invalid, duplicate, refused, or
    /// failed slot.
    pub fn attach_initial_extra_volumes(
        &mut self,
        initial: Vec<InitialExtraVolume>,
    ) -> Result<(), InitialExtraVolumeError> {
        validate_initial_slots(&initial)?;
        let mut attached = Vec::with_capacity(initial.len());
        for volume in initial {
            let slot = volume.slot;
            match self.attach_extra_volume(slot, volume.file, volume.read_only) {
                Ok(ExtraVolumeStatus::Done) => attached.push(slot),
                Ok(status) => {
                    self.rollback_attached(&attached);
                    return Err(InitialExtraVolumeError::Refused { slot, status });
                }
                Err(error) => {
                    self.rollback_attached(&attached);
                    return Err(InitialExtraVolumeError::Session { slot, error });
                }
            }
        }
        Ok(())
    }

    /// Boots or restores one sandbox and attaches `initial` extra data volumes through the same
    /// code path as runtime attach.
    ///
    /// On any attach failure, rolls back attached volumes and drops the session cleanly so no
    /// orphan VM or volume lock leaks.
    ///
    /// # Errors
    ///
    /// Returns [`InitialExtraVolumeError`].
    pub fn launch_with_extra_volumes(
        boot: Boot,
        initial: Vec<InitialExtraVolume>,
        activate: &mut dyn FnMut(&ActivationReceipt) -> Result<Activation, SessionError>,
    ) -> Result<Self, InitialExtraVolumeError> {
        validate_initial_slots(&initial)?;
        let mut session = Self::launch(boot, activate).map_err(InitialExtraVolumeError::Launch)?;
        if let Err(error) = session.attach_initial_extra_volumes(initial) {
            drop(session);
            return Err(error);
        }
        Ok(session)
    }

    /// Claims one prepared sterile sandbox and attaches `initial` extra data volumes through the
    /// same code path as runtime attach.
    ///
    /// # Errors
    ///
    /// Returns [`InitialExtraVolumeError`].
    pub fn assign_with_extra_volumes(
        &mut self,
        assignment: Assignment,
        initial: Vec<InitialExtraVolume>,
        activate: &mut dyn FnMut(&ActivationReceipt) -> Result<Activation, SessionError>,
    ) -> Result<(), InitialExtraVolumeError> {
        validate_initial_slots(&initial)?;
        self.assign(assignment, activate)
            .map_err(InitialExtraVolumeError::Launch)?;
        self.attach_initial_extra_volumes(initial)
    }

    fn rollback_attached(&mut self, slots: &[u8]) {
        if !self.is_usable() {
            return;
        }
        for &slot in slots.iter().rev() {
            if self.detach_extra_volume(slot).is_err() {
                break;
            }
        }
    }
}

fn validate_initial_slots(initial: &[InitialExtraVolume]) -> Result<(), InitialExtraVolumeError> {
    let mut seen_mask = 0_u8;
    for volume in initial {
        if volume.slot >= EXTRA_VOLUME_SLOT_COUNT {
            return Err(InitialExtraVolumeError::InvalidSlot(volume.slot));
        }
        let bit = 1_u8 << volume.slot;
        if seen_mask & bit != 0 {
            return Err(InitialExtraVolumeError::DuplicateSlot(volume.slot));
        }
        seen_mask |= bit;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
