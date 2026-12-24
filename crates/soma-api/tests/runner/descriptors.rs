//! The descriptor limit a started runner has.

use std::sync::Arc;

use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};

use crate::{
    control_plane::start_control_plane,
    facade::{Engine, opener},
    support::{config, scratch, start_runner},
};

/// Every forwarded call has a socket of its own, so under the usual soft limit one tenant's calls
/// took the descriptors of the whole runner.
#[tokio::test(flavor = "multi_thread")]
async fn a_started_runner_may_use_every_descriptor_its_host_allows() {
    let (control_plane, _state) = start_control_plane().await;
    let hard = getrlimit(Resource::Nofile).maximum;
    // One below, so the tests that run beside this one lose nothing.
    let lowered = Rlimit {
        current: hard.map(|limit| limit - 1),
        maximum: hard,
    };
    setrlimit(Resource::Nofile, lowered).expect("lowered");
    let config = config(control_plane, &scratch("descriptors"), 900);
    let _handle = start_runner(config, opener(&Arc::new(Engine::default()))).await;
    assert_eq!(getrlimit(Resource::Nofile).current, hard);
}
