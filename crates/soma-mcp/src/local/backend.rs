//! Which backend one tool call runs on, given what the server's operator allowed.

use soma_local::BackendSelection;

use crate::{BackendTarget, RuntimeRequest};

use super::LocalToolRuntime;

impl LocalToolRuntime {
    /// The backend a call that names `requested` runs on, or none when the operator did not
    /// allow it.
    pub(super) fn allowed(&self, requested: BackendTarget) -> Option<BackendTarget> {
        let open = matches!(requested, BackendTarget::Auto | BackendTarget::Local);
        match self.backend {
            Some(fixed) if !matches!(fixed, BackendTarget::Auto | BackendTarget::Local) => {
                (open || requested == fixed).then_some(fixed)
            }
            // On macOS the runtime's own automatic choice is Docker whenever its daemon answers.
            _ if open && cfg!(target_os = "macos") => Some(BackendTarget::Macos),
            _ if requested == BackendTarget::Docker => None,
            _ => Some(requested),
        }
    }
}

pub(super) const fn request_backend(request: &RuntimeRequest) -> BackendTarget {
    match request {
        RuntimeRequest::Doctor { backend } | RuntimeRequest::List { backend } => *backend,
        RuntimeRequest::Run(request) => request.backend(),
        RuntimeRequest::Launch(request) => request.backend(),
        RuntimeRequest::Exec(request) => request.backend(),
        RuntimeRequest::File(request) => request.backend(),
        RuntimeRequest::Terminal(request) => request.backend(),
        RuntimeRequest::Inspect(request) => request.backend(),
        RuntimeRequest::Stop(request) => request.backend(),
        RuntimeRequest::Destroy(request) => request.backend(),
    }
}

pub(super) const fn selection(target: BackendTarget) -> BackendSelection {
    match target {
        BackendTarget::Auto | BackendTarget::Local => BackendSelection::Auto,
        BackendTarget::Kvm => BackendSelection::Kvm,
        BackendTarget::Macos => BackendSelection::Macos,
        BackendTarget::Docker => BackendSelection::Docker,
    }
}
