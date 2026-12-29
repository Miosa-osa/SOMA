//! A stop whose sandbox is started again before the stop has detached its volume.

#[allow(
    dead_code,
    reason = "each integration test uses a subset of the shared fixtures"
)]
mod support;

use std::{sync::mpsc::channel, time::Duration};

use soma_api::owners::{Owners, Resource};
use support::{FIXTURE_INSTANCE_ID, FakeFacade, Mode, as_tenant, call};

const TENANT: &str = "wl-desktop-proof";
const VOLUME: &str = "759e3025aa11bb22cc33dd44ee55ff66";

/// The host tells a volume that is in use by the lock its machine takes when it is up. A detach
/// sent before that marked the volume of the starting machine as detached.
#[test]
fn a_stop_does_not_detach_the_volume_of_a_start_that_is_under_way() {
    let root = std::env::temp_dir().join(format!("soma-stop-beside-{}", std::process::id()));
    let _absent = std::fs::remove_dir_all(&root);
    let owners = Owners::in_directory(root.clone());
    for (resource, identity) in [
        (Resource::Sandbox, FIXTURE_INSTANCE_ID),
        (Resource::Volume, VOLUME),
    ] {
        owners.claim(resource, identity, TENANT).expect("claim");
    }
    let mut starting = FakeFacade::new(Mode::Succeed)
        .with_volume_binding(VOLUME, "/srv/soma/volumes/7/volume.img");
    starting.owners = Owners::in_directory(root.clone());
    let mut stopping = FakeFacade::new(Mode::Succeed).with_owned_volume(VOLUME, "attached");
    stopping.owners = Owners::in_directory(root.clone());

    let (answer, answered) = channel();
    let (early, was_early) = channel();
    starting.launch_meanwhile = Some(Box::new(move || {
        let (ended, end) = channel();
        std::thread::spawn(move || {
            let path = format!("/v1/sandboxes/{FIXTURE_INSTANCE_ID}/stop");
            let stop = as_tenant(TENANT, "POST", &path, "{}");
            let (status, body) = call(&mut stopping, &stop);
            let _ignored = answer.send((status, body, stopping.volume_operations.len()));
            let _ignored = ended.send(());
        });
        // A stop that does not wait for this start ends in here, whatever the machine's load
        // does to the length of this wait.
        let waited = end.recv_timeout(Duration::from_millis(300));
        early.send(waited.is_ok()).expect("the test waits");
        None
    }));

    let create = format!(
        r#"{{"image":"node:22","instance_id":"{FIXTURE_INSTANCE_ID}","volume_id":"{VOLUME}"}}"#
    );
    let (status, body) = call(
        &mut starting,
        &as_tenant(TENANT, "POST", "/v1/sandboxes", &create),
    );
    assert_eq!(status, 201, "{body}");
    assert!(
        !was_early.recv().expect("the start ran"),
        "the stop detached the volume while the machine that has it was starting"
    );
    let (status, body, detached) = answered
        .recv_timeout(Duration::from_secs(20))
        .expect("the stop follows the start");
    assert_eq!((status, detached), (200, 1), "{body}");
    std::fs::remove_dir_all(&root).expect("the owner records were on disk");
}
