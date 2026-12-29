use std::{
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

/// The engine's own test backend, shared whole.
#[allow(
    dead_code,
    unused_imports,
    unreachable_pub,
    reason = "the tests of this crate use part of it"
)]
#[path = "../../soma/tests/support/mod.rs"]
pub(crate) mod engine;

static NEXT_ROOT: AtomicU64 = AtomicU64::new(0);

pub(crate) struct TempRoot(PathBuf);

impl TempRoot {
    pub(crate) fn new(label: &str) -> Self {
        Self::under(&std::env::temp_dir(), label)
    }

    /// A root under `base` instead of the system temporary directory, for a test that needs a
    /// particular filesystem.
    pub(crate) fn under(base: &Path, label: &str) -> Self {
        let nonce = NEXT_ROOT.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock")
            .as_nanos();
        let path = base.join(format!(
            "soma-local-test-{}-{label}-{nanos}-{nonce}",
            std::process::id()
        ));
        Self(path)
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        if self
            .0
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with("soma-local-test-"))
        {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}
