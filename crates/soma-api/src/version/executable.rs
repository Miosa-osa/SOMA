//! The digest of the executable this process is running, for `GET /v1/version`.
//!
//! A control plane names a release by the digest of the installed `soma-api` binary. The file at
//! that path can be replaced while an older process keeps serving, so the path alone does not
//! say what is answering. This reads the image the kernel is executing, through
//! `/proc/self/exe`, which names that file even after its path was renamed over or removed.

use std::sync::OnceLock;

/// `sha256:<hex>` of the executable image of this process, or `None` when it cannot be read.
///
/// It is read once: the image of a running process does not change. Only Linux names the running
/// image apart from its path, so every other target answers `None` rather than hash whatever
/// file now has the path this process was started from.
#[must_use]
pub fn running_executable_digest() -> Option<&'static str> {
    static DIGEST: OnceLock<Option<String>> = OnceLock::new();
    DIGEST.get_or_init(read).as_deref()
}

#[cfg(target_os = "linux")]
fn read() -> Option<String> {
    use std::fmt::Write as _;
    use std::io::Read as _;

    use sha2::{Digest as _, Sha256};

    let mut image = std::fs::File::open("/proc/self/exe").ok()?;
    let mut hash = Sha256::new();
    let mut buffer = vec![0_u8; 1 << 16];
    loop {
        match image.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => hash.update(&buffer[..read]),
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return None,
        }
    }
    let mut text = String::from("sha256:");
    for byte in hash.finalize() {
        // Writing to a `String` cannot fail.
        let _ = write!(text, "{byte:02x}");
    }
    Some(text)
}

#[cfg(not(target_os = "linux"))]
const fn read() -> Option<String> {
    None
}
