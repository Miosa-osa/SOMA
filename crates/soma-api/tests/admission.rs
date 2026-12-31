#[allow(
    dead_code,
    reason = "each integration test uses a subset of the shared fixtures"
)]
mod support;

use std::{
    sync::mpsc::channel,
    thread,
    time::{Duration, Instant},
};

use soma_api::owners::{launching, releasing};
use support::{
    FIXTURE_INSTANCE_ID, anonymous, as_tenant,
    held_pool::{SANDBOX_SHARE, exchange, in_flight, service_with_one_create_place, status},
    identified,
};

fn create() -> String {
    identified("POST", "/v1/sandboxes", r#"{"image":"node:22"}"#)
}

#[test]
fn a_create_over_the_limit_is_refused_at_once_and_other_routes_still_serve() {
    let (release, held) = channel();
    let service = service_with_one_create_place(1, held);
    let address = service.address.clone();

    // The first create takes the only place and waits inside the service.
    let first = in_flight(&service, &create(), 1).remove(0);

    let started = Instant::now();
    let refused = exchange(&address, &create());
    let waited = started.elapsed();

    assert_eq!(status(&refused), 503, "{refused}");
    assert!(refused.contains("\r\nretry-after: 0\r\n"), "{refused}");
    assert!(refused.contains(r#""code":"runtime_busy""#), "{refused}");
    assert!(refused.contains(r#""retryable":true"#), "{refused}");
    // Refused without waiting for a facade, which would take the pool's one-second timeout.
    assert!(waited < Duration::from_millis(500), "waited {waited:?}");

    // A restore starts a machine too, and is refused by its own name.
    let restore = format!("/v1/sandboxes/{FIXTURE_INSTANCE_ID}/restore");
    let restore = exchange(&address, &identified("POST", &restore, "{}"));
    assert_eq!(status(&restore), 503, "{restore}");
    assert!(restore.contains("sandbox.restore"), "{restore}");

    // A route that is not a create is not counted against the limit.
    let listed = exchange(&address, &identified("GET", "/v1/sandboxes", ""));
    assert_eq!(status(&listed), 200, "{listed}");
    // An unidentified create learns it is unidentified, not that the runner is busy.
    let unidentified = exchange(&address, &anonymous("POST", "/v1/sandboxes", "{}"));
    assert_eq!(status(&unidentified), 401, "{unidentified}");

    release.send(()).expect("release the first create");
    let first = first.join().expect("first create completed");
    assert_eq!(status(&first), 201, "{first}");
    assert!(!first.contains("retry-after"), "{first}");

    // The finished create gave its place back.
    let next = exchange(&address, &create());
    assert_eq!(status(&next), 201, "{next}");
}

fn command_at(tenant: &str, instance: &str) -> String {
    let path = format!("/v1/sandboxes/{instance}/commands");
    as_tenant(tenant, "POST", &path, r#"{"executable":"/bin/true"}"#)
}

#[test]
fn a_sandbox_with_its_share_of_requests_waiting_refuses_the_next_but_can_still_be_ended() {
    let (release, held) = channel();
    let service = service_with_one_create_place(SANDBOX_SHARE, held);
    let address = service.address.clone();
    let path = format!("/v1/sandboxes/{FIXTURE_INSTANCE_ID}");
    let command = command_at("soma-platform", FIXTURE_INSTANCE_ID);

    let waiting = in_flight(&service, &command, SANDBOX_SHARE);

    let refused = exchange(&address, &command);
    assert_eq!(status(&refused), 429, "{refused}");
    assert!(refused.contains(r#""code":"sandbox_busy""#), "{refused}");
    // None of these takes the sandbox's turn, but each asks the machine's host, which answers
    // nothing else while a command runs: each waits on a facade as a command behind it does.
    let upgrade = "x-soma-tenant: soma-platform\r\nconnection: Upgrade\r\nupgrade: soma-tunnel";
    for hosted in [
        identified("POST", &format!("{path}/pause"), ""),
        identified("POST", &format!("{path}/resume"), ""),
        identified("POST", &format!("{path}/checkpoints"), ""),
        identified("GET", &path, ""),
        identified("POST", &format!("{path}/network/egress"), ""),
        identified("DELETE", &format!("{path}/network/egress/w1"), ""),
        // Reading the size, or the automatic sizing, asks the machine's host as changing it does.
        identified("GET", &format!("{path}/resources"), ""),
        identified("PATCH", &format!("{path}/resources"), r#"{"cpu_count":1}"#),
        identified("GET", &format!("{path}/autosize"), ""),
        identified("PUT", &format!("{path}/autosize"), "{}"),
        // A volume operation names its sandbox in the body, and is counted at it all the same.
        identified("POST", "/v1/volumes/attach", &volume_body()),
        identified("POST", "/v1/volumes/detach", &volume_body()),
        identified("POST", "/v1/volumes/destroy", &volume_body()),
        // `Host` in this case, so `exchange` does not put a `connection: close` before it.
        format!("GET {path}/tunnel/8080 HTTP/1.1\r\nHost: localhost\r\n{upgrade}\r\n\r\n"),
    ] {
        let refused = exchange(&address, &hosted);
        assert_eq!(status(&refused), 429, "{hosted}: {refused}");
    }
    let stopped = exchange(&address, &identified("POST", &format!("{path}/stop"), ""));
    assert_eq!(status(&stopped), 200, "{stopped}");
    let destroyed = exchange(&address, &identified("DELETE", &path, ""));
    assert_eq!(status(&destroyed), 200, "{destroyed}");

    for _ in 0..SANDBOX_SHARE {
        release.send(()).expect("release one waiting command");
    }
    for command in waiting {
        let served = command.join().expect("a waiting command completed");
        assert_eq!(status(&served), 200, "a share is not refused: {served}");
    }
    let next = exchange(&address, &command);
    assert_eq!(status(&next), 200, "the place was given back: {next}");
}

fn volume_body() -> String {
    // An identity in capitals names the same sandbox, and must not be a place of its own.
    let instance = FIXTURE_INSTANCE_ID.to_uppercase();
    format!(
        r#"{{"operation_id":"a1","instance_id":"{instance}","volume_id":"b2","request_fingerprint":"c3"}}"#
    )
}

/// The host daemon answers no read of a volume while it repairs one, so reads wait on a facade
/// each. A read names no sandbox and is counted at the volume.
#[test]
fn a_volume_with_its_share_of_reads_waiting_refuses_the_next_and_another_volume_is_read() {
    let (release, held) = channel();
    let service = service_with_one_create_place(SANDBOX_SHARE, held);
    let address = service.address.clone();
    let read = |volume: &str| identified("GET", &format!("/v1/volumes/{volume}"), "");

    let waiting = in_flight(&service, &read("ab"), SANDBOX_SHARE);
    let refused = exchange(&address, &read("AB"));
    assert_eq!(status(&refused), 429, "{refused}");
    assert_eq!(status(&exchange(&address, &read("cd"))), 200);

    for _ in 0..SANDBOX_SHARE {
        release.send(()).expect("release one waiting read");
    }
    for read in waiting {
        assert_eq!(status(&read.join().expect("a waiting read completed")), 200);
    }
}

/// A stop waits for the command its sandbox runs, on a pooled facade. Sent often enough to one
/// busy sandbox, stops alone would hold the pool, so only two may wait at a sandbox. They are
/// counted apart from a destroy, which is what ends a sandbox whose stops are still waiting.
#[test]
fn a_sandbox_with_stops_waiting_refuses_the_next_stop_and_can_still_be_destroyed() {
    let (release, held) = channel();
    let service = service_with_one_create_place(2, held);
    let address = service.address.clone();
    let path = format!("/v1/sandboxes/{FIXTURE_INSTANCE_ID}");
    let stop = identified("POST", &format!("{path}/stop"), "");

    let waiting = in_flight(&service, &stop, 2);

    let refused = exchange(&address, &stop);
    assert_eq!(status(&refused), 429, "{refused}");
    assert!(refused.contains(r#""code":"sandbox_busy""#), "{refused}");
    assert!(refused.contains("sandbox.stop"), "{refused}");
    let suspend = identified("POST", &format!("{path}/suspend"), "");
    let refused = exchange(&address, &suspend);
    assert_eq!(
        status(&refused),
        429,
        "a suspension waits as a stop: {refused}"
    );
    let destroyed = exchange(&address, &identified("DELETE", &path, ""));
    assert_eq!(status(&destroyed), 200, "{destroyed}");

    for _ in 0..2 {
        release.send(()).expect("release one waiting stop");
    }
    for stop in waiting {
        let served = stop.join().expect("a waiting stop completed");
        assert_eq!(status(&served), 200, "{served}");
    }
    assert_eq!(status(&exchange(&address, &stop)), 200);
}

/// One sandbox may hold four of the eight workers and one tenant five, so a tenant reaches its own
/// bound across two sandboxes with neither of them full. The refusal is the tenant's alone.
#[test]
fn a_tenant_with_its_share_of_requests_waiting_is_refused_and_another_tenant_is_served() {
    const OTHER_INSTANCE: &str = "0123456789abcdef0123456789abcdef";
    const TENANT_SHARE: usize = 5;
    let (release, held) = channel();
    let service = service_with_one_create_place(TENANT_SHARE, held);
    let address = service.address.clone();

    let mut waiting = in_flight(&service, &command_at("acme", FIXTURE_INSTANCE_ID), 3);
    waiting.extend(in_flight(&service, &command_at("acme", OTHER_INSTANCE), 2));

    let refused = exchange(&address, &command_at("acme", OTHER_INSTANCE));
    assert_eq!(status(&refused), 503, "{refused}");
    assert!(refused.contains(r#""code":"runtime_busy""#), "{refused}");
    assert!(refused.contains(r#""retryable":true"#), "{refused}");
    // Neither tenant owns a sandbox of the fake facade, so one that is admitted reads it as absent.
    let other = exchange(&address, &command_at("globex", OTHER_INSTANCE));
    assert_eq!(status(&other), 404, "{other}");

    for _ in 0..TENANT_SHARE {
        release.send(()).expect("release one waiting command");
    }
    for command in waiting {
        let served = command.join().expect("a waiting command completed");
        assert_eq!(status(&served), 404, "a share is not refused: {served}");
    }
    let next = exchange(&address, &command_at("acme", OTHER_INSTANCE));
    assert_eq!(status(&next), 404, "the place was given back: {next}");
}

/// The record sweep forgets the owner of an identity it releases, and a launch relies on the
/// owner it has just claimed. The sweep leaves an identity that is launching alone, and a launch
/// waits for a release of the same identity to finish.
#[test]
fn a_release_skips_an_identity_that_is_launching_and_a_launch_waits_for_a_release() {
    let identity = soma::InstanceId::new("5eed5eed5eed5eed5eed5eed5eed5eed").expect("identity");
    let launch = launching(None, &identity).expect("held");
    assert!(
        releasing(None, &identity).expect("no lock").is_none(),
        "a launch holds the identity"
    );
    drop(launch);

    let release = releasing(None, &identity)
        .expect("no lock")
        .expect("nothing holds the identity");
    let waiting = {
        let identity = identity.clone();
        thread::spawn(move || drop(launching(None, &identity)))
    };
    thread::sleep(Duration::from_millis(100));
    assert!(!waiting.is_finished(), "the launch overtook the release");
    drop(release);
    waiting.join().expect("the launch went ahead");
    assert!(
        releasing(None, &identity).expect("no lock").is_some(),
        "the launch gave it back"
    );
}
