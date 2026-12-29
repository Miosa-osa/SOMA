//! Which backend one tool call runs on, given what the server's operator allowed.

use soma::BackendKind;
use soma_local::BackendSelection;

use crate::{BackendTarget, RuntimeRequest};

use super::LocalToolRuntime;

impl LocalToolRuntime {
    /// The backend a call that names `requested` runs on, or none when the operator did not
    /// allow it.
    pub(super) fn allowed(&self, requested: BackendTarget) -> Option<BackendTarget> {
        resolve(self.backend, requested, cfg!(target_os = "macos"))
    }
}

/// What `requested` resolves to on a server whose operator fixed `fixed`, on macOS or not.
///
/// A call that leaves the choice open (`auto` or `local`) on a macOS server with no fixed backend
/// gets the Apple virtual machine. This is deliberately not what `soma --backend auto` does on
/// the same host: the command line hands the open choice to the local runtime, which picks Docker
/// whenever its daemon answers. A person at a command line can see and accept a shared kernel,
/// and an agent's tool call cannot accept it for them, so here Docker is only ever the
/// operator's `--backend docker`. Two consequences follow from the shared state root, where a
/// sandbox is served only by the backend that launched it. A sandbox `soma` launched on Docker
/// through `auto` is refused by an open call here, and is reached by starting this server with
/// `--backend docker`. A sandbox an open call launched here is an Apple virtual machine, which
/// `soma --backend auto` refuses while Docker's daemon answers, and is reached with
/// `soma --backend macos`.
fn resolve(
    fixed: Option<BackendTarget>,
    requested: BackendTarget,
    macos: bool,
) -> Option<BackendTarget> {
    let open = matches!(requested, BackendTarget::Auto | BackendTarget::Local);
    match fixed {
        Some(fixed) if !matches!(fixed, BackendTarget::Auto | BackendTarget::Local) => {
            (open || requested == fixed).then_some(fixed)
        }
        _ if open && macos => Some(BackendTarget::Macos),
        _ if requested == BackendTarget::Docker => None,
        _ => Some(requested),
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

/// The name a tool call gives the backend that runs a sandbox. No tool call can name a remote one.
pub(super) const fn served_by(backend: BackendKind) -> Option<BackendTarget> {
    match backend {
        BackendKind::LinuxKvm => Some(BackendTarget::Kvm),
        BackendKind::MacosVirtualization => Some(BackendTarget::Macos),
        BackendKind::DockerContainer => Some(BackendTarget::Docker),
        BackendKind::Remote => None,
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

#[cfg(test)]
mod tests {
    use super::{BackendTarget, resolve};

    /// The command line's `auto` picks Docker on macOS when its daemon answers. This server's
    /// open choice never does, whatever is installed, and only the operator changes that.
    #[test]
    fn an_open_call_on_macos_is_an_apple_machine_unless_the_operator_chose_docker() {
        for open in [BackendTarget::Auto, BackendTarget::Local] {
            assert_eq!(resolve(None, open, true), Some(BackendTarget::Macos));
            assert_eq!(
                resolve(Some(BackendTarget::Docker), open, true),
                Some(BackendTarget::Docker)
            );
            // Off macOS the open choice stays open, and the local runtime never resolves it to
            // Docker there.
            assert_eq!(resolve(None, open, false), Some(open));
        }
        assert_eq!(resolve(None, BackendTarget::Docker, true), None);
    }
}
