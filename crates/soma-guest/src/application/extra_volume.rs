use crate::Error;

/// Number of extra dynamic data-volume slots (`/dev/vdd` through `/dev/vdg`,
/// fixed guest mountpoints `/mnt/volumes/0` through `/mnt/volumes/3`).
pub const EXTRA_VOLUME_SLOT_COUNT: u8 = 4;

const ACTION_MOUNT: u8 = 1;
const ACTION_UNMOUNT: u8 = 2;
const FLAG_READ_ONLY: u8 = 0x01;

/// An authenticated mount transition on one declared extra data-volume slot (`0..4`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExtraVolumeAction {
    /// Mount `/dev/vd{d..g}` at `/mnt/volumes/<slot>`.
    Mount {
        /// Whether the guest must mount read-only (`MS_RDONLY` with `noload`).
        read_only: bool,
    },
    /// Flush and unmount `/mnt/volumes/<slot>` without lazy detach and reclaim `O_EXCL`.
    Unmount,
}

/// One authenticated request targeting an extra data-volume slot (`0..4`).
///
/// The wire payload is fixed at three bytes (`[slot, action, flags]`) and carries zero guest
/// paths: slot `N` always maps to `/mnt/volumes/N`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ExtraVolumeRequest {
    slot: u8,
    action: ExtraVolumeAction,
}

impl ExtraVolumeRequest {
    /// Builds one validated request for `slot` (`0..4`).
    ///
    /// # Errors
    ///
    /// Returns [`Error::ApplicationMessageRejected`] when `slot >= EXTRA_VOLUME_SLOT_COUNT`.
    pub const fn new(slot: u8, action: ExtraVolumeAction) -> Result<Self, Error> {
        if slot >= EXTRA_VOLUME_SLOT_COUNT {
            return Err(Error::ApplicationMessageRejected);
        }
        Ok(Self { slot, action })
    }

    /// Builds one validated mount request for `slot` (`0..4`).
    ///
    /// # Errors
    ///
    /// Returns [`Error::ApplicationMessageRejected`] when `slot >= EXTRA_VOLUME_SLOT_COUNT`.
    pub const fn mount(slot: u8, read_only: bool) -> Result<Self, Error> {
        Self::new(slot, ExtraVolumeAction::Mount { read_only })
    }

    /// Builds one validated unmount request for `slot` (`0..4`).
    ///
    /// # Errors
    ///
    /// Returns [`Error::ApplicationMessageRejected`] when `slot >= EXTRA_VOLUME_SLOT_COUNT`.
    pub const fn unmount(slot: u8) -> Result<Self, Error> {
        Self::new(slot, ExtraVolumeAction::Unmount)
    }

    /// The targeted extra volume slot (`0..4`).
    #[must_use]
    pub const fn slot(self) -> u8 {
        self.slot
    }

    /// The requested mount transition.
    #[must_use]
    pub const fn action(self) -> ExtraVolumeAction {
        self.action
    }

    /// Builds an infallible [`ExtraVolumeOutcome`] for this validated request's slot.
    #[must_use]
    pub const fn outcome(self, status: ExtraVolumeStatus) -> ExtraVolumeOutcome {
        ExtraVolumeOutcome {
            slot: self.slot,
            status,
        }
    }

    pub(super) const fn encode_body(self) -> [u8; 3] {
        match self.action {
            ExtraVolumeAction::Mount { read_only } => [
                self.slot,
                ACTION_MOUNT,
                if read_only { FLAG_READ_ONLY } else { 0 },
            ],
            ExtraVolumeAction::Unmount => [self.slot, ACTION_UNMOUNT, 0],
        }
    }

    pub(super) fn decode(body: &[u8]) -> Result<Self, Error> {
        let [slot, action, flags] = *body else {
            return Err(Error::ApplicationMessageRejected);
        };
        let action = match (action, flags) {
            (ACTION_MOUNT, 0) => ExtraVolumeAction::Mount { read_only: false },
            (ACTION_MOUNT, FLAG_READ_ONLY) => ExtraVolumeAction::Mount { read_only: true },
            (ACTION_UNMOUNT, 0) => ExtraVolumeAction::Unmount,
            _ => return Err(Error::ApplicationMessageRejected),
        };
        Self::new(slot, action)
    }
}

/// Structured status reported for an extra data-volume transition.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum ExtraVolumeStatus {
    /// The requested mount state is now in effect.
    Done = 0,
    /// This guest or Generation does not offer extra data-volume transitions.
    Unsupported = 1,
    /// The slot index is out of range or not declared by this Generation.
    InvalidSlot = 2,
    /// The mountpoint or a child bind mount is busy; the previous mount remains intact.
    Busy = 3,
    /// The expected block device node is absent or not a block device.
    MissingDevice = 4,
    /// The device did not expand past its placeholder or failed ext4 superblock verification.
    InvalidFilesystem = 5,
    /// The kernel refused `mount`; the exclusive offline lease was reclaimed.
    MountFailed = 6,
    /// The kernel refused `umount2` for a reason other than `EBUSY`; previous mount remains.
    UnmountFailed = 7,
    /// The slot is already mounted.
    AlreadyMounted = 8,
    /// The slot is not mounted.
    NotMounted = 9,
    /// The guest could not restore a clean offline or mounted state after a partial failure.
    Inconsistent = 10,
}

impl ExtraVolumeStatus {
    /// Decodes one canonical status tag byte.
    #[must_use]
    pub const fn from_u8(byte: u8) -> Option<Self> {
        match byte {
            0 => Some(Self::Done),
            1 => Some(Self::Unsupported),
            2 => Some(Self::InvalidSlot),
            3 => Some(Self::Busy),
            4 => Some(Self::MissingDevice),
            5 => Some(Self::InvalidFilesystem),
            6 => Some(Self::MountFailed),
            7 => Some(Self::UnmountFailed),
            8 => Some(Self::AlreadyMounted),
            9 => Some(Self::NotMounted),
            10 => Some(Self::Inconsistent),
            _ => None,
        }
    }
}

/// The guest's single answer to an [`ExtraVolumeRequest`].
///
/// Encoded on the wire as `[slot: u8, status: u8]`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ExtraVolumeOutcome {
    slot: u8,
    status: ExtraVolumeStatus,
}

impl ExtraVolumeOutcome {
    /// Builds one validated outcome for `slot` (`0..4`).
    ///
    /// # Errors
    ///
    /// Returns [`Error::ApplicationMessageRejected`] when `slot >= EXTRA_VOLUME_SLOT_COUNT`.
    pub const fn new(slot: u8, status: ExtraVolumeStatus) -> Result<Self, Error> {
        if slot >= EXTRA_VOLUME_SLOT_COUNT {
            return Err(Error::ApplicationMessageRejected);
        }
        Ok(Self { slot, status })
    }

    /// The extra volume slot this answer describes (`0..4`).
    #[must_use]
    pub const fn slot(self) -> u8 {
        self.slot
    }

    /// The structured outcome status.
    #[must_use]
    pub const fn status(self) -> ExtraVolumeStatus {
        self.status
    }

    /// Whether the requested transition completed.
    #[must_use]
    pub const fn is_done(self) -> bool {
        matches!(self.status, ExtraVolumeStatus::Done)
    }

    pub(super) const fn encode_body(self) -> [u8; 2] {
        [self.slot, self.status as u8]
    }

    pub(super) fn decode(body: &[u8]) -> Result<Self, Error> {
        let [slot, status] = *body else {
            return Err(Error::ApplicationMessageRejected);
        };
        let status = ExtraVolumeStatus::from_u8(status).ok_or(Error::ApplicationMessageRejected)?;
        Self::new(slot, status)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{GuestMessage, HostMessage, OperationId};

    #[test]
    fn extra_volume_requests_and_outcomes_round_trip_canonically() {
        let operation = OperationId::new([0x42; 16]).expect("operation");
        for slot in 0..EXTRA_VOLUME_SLOT_COUNT {
            for action in [
                ExtraVolumeAction::Mount { read_only: false },
                ExtraVolumeAction::Mount { read_only: true },
                ExtraVolumeAction::Unmount,
            ] {
                let request = ExtraVolumeRequest::new(slot, action).expect("valid request");
                let message = HostMessage::extra_volume(operation, request);
                let encoded = message.encode().expect("encodes");
                assert_eq!(HostMessage::decode(&encoded), Ok(message));
                assert_eq!(
                    GuestMessage::decode(&encoded),
                    Err(Error::ApplicationMessageRejected)
                );
            }
            for status_byte in 0..=10 {
                let status = ExtraVolumeStatus::from_u8(status_byte).expect("status");
                let outcome = ExtraVolumeOutcome::new(slot, status).expect("valid outcome");
                let message = GuestMessage::extra_volume_outcome(operation, outcome);
                let encoded = message.encode().expect("encodes");
                assert_eq!(GuestMessage::decode(&encoded), Ok(message));
                assert_eq!(
                    HostMessage::decode(&encoded),
                    Err(Error::ApplicationMessageRejected)
                );
            }
        }
    }

    #[test]
    fn hostile_extra_volume_wire_bodies_are_rejected() {
        assert_eq!(
            ExtraVolumeRequest::mount(4, false),
            Err(Error::ApplicationMessageRejected)
        );
        assert_eq!(
            ExtraVolumeOutcome::new(4, ExtraVolumeStatus::Done),
            Err(Error::ApplicationMessageRejected)
        );
        for hostile_request in [
            &[][..],
            &[0, 1],
            &[0, 1, 0, 0],
            &[4, 1, 0],
            &[0, 0, 0],
            &[0, 3, 0],
            &[0, 1, 2],
            &[0, 1, 3],
            &[0, 2, 1],
        ] {
            assert_eq!(
                ExtraVolumeRequest::decode(hostile_request),
                Err(Error::ApplicationMessageRejected),
                "{hostile_request:?}"
            );
        }
        for hostile_outcome in [&[][..], &[0], &[0, 0, 0], &[4, 0], &[0, 11], &[0, 255]] {
            assert_eq!(
                ExtraVolumeOutcome::decode(hostile_outcome),
                Err(Error::ApplicationMessageRejected),
                "{hostile_outcome:?}"
            );
        }
    }
}
