//! What the volume store answers a readiness read with.

/// What the volume store can say about serving a new volume, before any attach is tried.
///
/// It is the store's own answer to the two questions an attach that creates a volume asks: is
/// the root on this host's encrypted data mount, and does the root keep its reserve free. A
/// placer that reads it does not have to restate the store's root, mount name or reserve.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct StoreReadiness {
    /// Whether the volume root is on this host's encrypted data mount.
    pub encrypted: bool,
    /// The bytes an unprivileged writer may still use on the volume root, less what the copies
    /// under way may yet write, when it was measured.
    pub free_bytes: Option<u64>,
    /// The free bytes the root keeps for the volumes it already holds.
    pub reserve_bytes: u64,
}

impl StoreReadiness {
    /// The answer of a store that serves no volume at all.
    pub const UNSERVED: Self = Self {
        encrypted: false,
        free_bytes: None,
        reserve_bytes: 0,
    };

    /// Whether the root has room for another volume: an unmeasured root is not refused.
    #[must_use]
    pub const fn has_room(&self) -> bool {
        match self.free_bytes {
            Some(free) => free >= self.reserve_bytes,
            None => true,
        }
    }

    /// Whether an attach that creates a volume would pass the store's own preconditions.
    #[must_use]
    pub const fn accepts_new_volumes(&self) -> bool {
        self.encrypted && self.has_room()
    }
}
