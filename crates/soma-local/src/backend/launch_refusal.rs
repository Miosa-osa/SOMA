//! What a launch may ask for that only the KVM backend does.
//!
//! The Docker and macOS backends serve every launch on demand, without a volume, a window or a
//! Suspension. A launch that asked for one was served without it and answered as ready.

use soma::{BackendFailureKind, LaunchRequest};

/// Why a backend other than KVM must refuse `request` before it creates anything.
pub(super) const fn refusal<P>(request: &LaunchRequest<'_, P>) -> Option<BackendFailureKind> {
    if request.require_prepared() {
        return Some(BackendFailureKind::PreparedNotOffered);
    }
    if request.volume().is_some() || request.windowed() || request.resume().is_some() {
        return Some(BackendFailureKind::Unsupported);
    }
    None
}
