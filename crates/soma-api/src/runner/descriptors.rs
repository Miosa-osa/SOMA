//! The descriptors a runner needs for the connections it lets others open.

use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};

use crate::runner::{RunnerConfig, limits::PEER_CALLS};

/// Raises the soft descriptor limit to the hard one, and warns when that is too few.
///
/// Every forwarded call has a socket of its own here and one at the owner, so under the usual
/// soft limit of 1024 the clients of one tenant could take the descriptors every tenant's
/// connections come from.
pub(super) fn raise_limit(config: &RunnerConfig) {
    let mut limit = getrlimit(Resource::Nofile);
    if limit.current != limit.maximum {
        let raised = Rlimit {
            current: limit.maximum,
            maximum: limit.maximum,
        };
        if setrlimit(Resource::Nofile, raised).is_ok() {
            limit = raised;
        }
    }
    let wanted = wanted(config);
    if let Some(current) = limit.current.filter(|current| *current < wanted) {
        eprintln!(
            "soma-api: WARN: the descriptor limit is {current} and could not be raised to the {wanted} this runner's connections may need; when it is reached, calls fail for every tenant"
        );
    }
}

/// What the runner's connections alone may hold: every public one, and for each peer the calls
/// sent to it and the calls it sends here.
fn wanted(config: &RunnerConfig) -> u64 {
    let peers = config.peers.as_ref().map_or(0, |peers| peers.runners.len());
    let connections = PEER_CALLS
        .saturating_mul(2)
        .saturating_mul(peers)
        .saturating_add(config.max_connections);
    u64::try_from(connections).unwrap_or(u64::MAX)
}
