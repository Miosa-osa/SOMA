use std::sync::Mutex;
use std::time::{Duration, Instant};

use soma::{InstanceId, SandboxLiveness};

use super::DockerBackend;
use super::command::{CONTROL_TIMEOUT, command};

/// How long a liveness question waits for the daemon.
///
/// It is asked once for every recorded sandbox when they are listed, so it cannot take the time
/// an operation on one sandbox may.
const LIVENESS_TIMEOUT: Duration = Duration::from_secs(3);

/// How long after an unanswered liveness question the next ones are not put to the daemon.
const SILENCE: Duration = Duration::from_secs(5);

/// When the daemon last left a liveness question unanswered.
static UNANSWERED: Mutex<Option<Instant>> = Mutex::new(None);

pub(super) fn container_name(instance: &InstanceId) -> String {
    format!("soma-{}", instance.as_str())
}

/// What the daemon says about one container right now.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ContainerState {
    Running,
    Paused,
    /// It is being created, started, or removed, and is neither running nor ended.
    Changing,
    /// It has ended, and nothing runs in it.
    Stopped,
    /// The daemon answered, and has no such container.
    Absent,
    /// The daemon gave no answer, so nothing is known.
    Unreachable,
}

/// Asks for the container by listing it, because a listing without it succeeds: a missing
/// container and a daemon that did not answer are then two different results.
pub(super) fn state(name: &str) -> ContainerState {
    state_within(name, CONTROL_TIMEOUT)
}

fn state_within(name: &str, timeout: Duration) -> ContainerState {
    // Docker keeps names with a leading slash, and a client that stands in for it may not.
    let filter = format!("name=^/?{name}$");
    let listed = command(
        &["ps", "--all", "--filter", &filter, "--format", "{{.State}}"],
        timeout,
    );
    if !listed.succeeded() {
        return ContainerState::Unreachable;
    }
    match String::from_utf8_lossy(&listed.stdout.bytes).trim() {
        "" => ContainerState::Absent,
        "running" => ContainerState::Running,
        "paused" => ContainerState::Paused,
        "exited" | "dead" | "stopped" => ContainerState::Stopped,
        _ => ContainerState::Changing,
    }
}

/// What one attempt to remove a container came to.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Removal {
    Removed,
    /// There was none to remove.
    Nothing,
    /// It may still be there.
    Failed,
}

/// Removes the container and the anonymous volumes its image declared, and proves it is gone.
pub(super) fn remove(name: &str) -> Removal {
    let removed = command(&["rm", "--force", "--volumes", name], CONTROL_TIMEOUT);
    // The client names each container it removed, and nothing for one it did not find.
    if removed.succeeded() && removed.stdout.bytes.trim_ascii() == name.as_bytes() {
        Removal::Removed
    } else if state(name) == ContainerState::Absent {
        Removal::Nothing
    } else {
        Removal::Failed
    }
}

impl DockerBackend {
    /// Whether the daemon still runs this Instance's container.
    pub(in crate::backend) fn liveness(instance: &InstanceId) -> SandboxLiveness {
        // Held while asking, so that callers behind a silent daemon share one wait.
        let mut unanswered = UNANSWERED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if unanswered.is_some_and(|since| since.elapsed() < SILENCE) {
            return SandboxLiveness::Unknown;
        }
        let state = state_within(&container_name(instance), LIVENESS_TIMEOUT);
        *unanswered = (state == ContainerState::Unreachable).then(Instant::now);
        match state {
            ContainerState::Running | ContainerState::Paused => SandboxLiveness::Live,
            ContainerState::Stopped | ContainerState::Absent => SandboxLiveness::Absent,
            ContainerState::Changing | ContainerState::Unreachable => SandboxLiveness::Unknown,
        }
    }
}
