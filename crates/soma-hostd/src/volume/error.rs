//! Why a volume operation was refused, in the vocabulary the wire carries.
//!
//! Every refusal names one concrete reason so the control plane maps a typed code rather than
//! reading a message, which is the same rule the worker and Instance refusals already follow.

use std::fmt;

/// Why a volume operation was refused.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum VolumeError {
    /// No sidecar and no file name this volume.
    Missing(&'static str),
    /// The volume is in use, attached to another Instance, or being deleted.
    Busy(&'static str),
    /// The offline repair could not make the file consistent.
    FsckFailed(&'static str),
    /// The filesystem carries damage the automatic repair policy refuses to fix.
    RepairRefused(&'static str),
    /// The host has no encrypted data mount, or the volume's key could not be made or removed.
    Encryption(&'static str),
    /// The requested class or byte size does not fit the volume, or its geometry disagrees.
    Geometry(&'static str),
    /// A replay presented a changed intent under an operation that already ran.
    ChangedIntent,
    /// The durable records refused the append, or hold a record that fails its checksum.
    Ledger(&'static str),
    /// The volume store has no room for another volume.
    Capacity(&'static str),
    /// The request names an Instance the volume is not bound to, so nothing was changed.
    InstanceMismatch(&'static str),
    /// The volume belongs to a different tenant than the request.
    WrongTenant(&'static str),
    /// The data volume or target extra slot is already attached.
    AlreadyAttached(&'static str),
    /// A workspace operation targeted a data volume, or a data operation targeted a workspace.
    WrongKind(&'static str),
    /// The requested extra data-volume slot is outside `0..4`.
    InvalidSlot(&'static str),
}

impl VolumeError {
    /// The detail this refusal carries.
    #[must_use]
    pub const fn detail(&self) -> &'static str {
        match self {
            Self::Missing(detail)
            | Self::Busy(detail)
            | Self::FsckFailed(detail)
            | Self::RepairRefused(detail)
            | Self::Encryption(detail)
            | Self::Geometry(detail)
            | Self::Ledger(detail)
            | Self::Capacity(detail)
            | Self::InstanceMismatch(detail)
            | Self::WrongTenant(detail)
            | Self::AlreadyAttached(detail)
            | Self::WrongKind(detail)
            | Self::InvalidSlot(detail) => detail,
            Self::ChangedIntent => "changed intent under a replayed volume operation",
        }
    }
}

impl fmt::Display for VolumeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.detail())
    }
}

impl std::error::Error for VolumeError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_refusal_has_a_readable_detail() {
        let errors = [
            VolumeError::Missing("no sidecar"),
            VolumeError::Busy("attached elsewhere"),
            VolumeError::FsckFailed("unrepairable"),
            VolumeError::RepairRefused("damage beyond policy"),
            VolumeError::Encryption("key unsealed"),
            VolumeError::Geometry("below the volume class"),
            VolumeError::ChangedIntent,
            VolumeError::Ledger("checksum"),
            VolumeError::Capacity("full"),
            VolumeError::InstanceMismatch("bound elsewhere"),
            VolumeError::WrongTenant("belongs to another tenant"),
            VolumeError::AlreadyAttached("already attached"),
            VolumeError::WrongKind("wrong volume kind"),
            VolumeError::InvalidSlot("slot out of range"),
        ];
        for error in errors {
            assert!(!error.detail().is_empty());
            assert!(!error.to_string().is_empty());
        }
    }
}
