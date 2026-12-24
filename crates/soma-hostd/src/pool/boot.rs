//! Which boot of the host a worker was started in.
//!
//! No process outlives the boot it started in. A Running record therefore carries the mark of its
//! boot, and a restart that reads another one knows the worker is gone without asking a launcher
//! that cannot tell.

use sha2::{Digest, Sha256};

/// Where the kernel names this boot.
const BOOT_ID: &str = "/proc/sys/kernel/random/boot_id";

/// The mark of one boot: a digest of the kernel's name for it.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct BootMark([u8; 32]);

impl BootMark {
    /// The mark of the boot the kernel calls `id`.
    #[must_use]
    pub fn of(id: &str) -> Self {
        let mut hasher = Sha256::new();
        hasher.update(b"SOMABOOT");
        hasher.update(id.trim().as_bytes());
        Self(hasher.finalize().into())
    }

    /// The mark of the boot this process runs in, or none when the kernel does not name it.
    #[must_use]
    pub fn current() -> Option<Self> {
        let id = std::fs::read_to_string(BOOT_ID).ok()?;
        (!id.trim().is_empty()).then(|| Self::of(&id))
    }

    pub(crate) const fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    pub(crate) const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}
