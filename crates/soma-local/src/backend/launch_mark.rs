//! What tells the container of one launch from another container under the same name.

use std::time::{SystemTime, UNIX_EPOCH};

/// A value no other launch on this host carries.
///
/// The name and the Instance label of a container are the caller's, so they say nothing about
/// which launch made it.
pub(super) fn launch_mark() -> String {
    let since_epoch = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    format!("{}-{}", std::process::id(), since_epoch.as_nanos())
}
