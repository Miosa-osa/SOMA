//! What the record sweep does with the owner of an ended sandbox whose volume is still bound to it
//! (ADR 0055).

#[allow(
    dead_code,
    reason = "each integration test uses a subset of the shared fixtures"
)]
mod support;

use std::time::{Duration, Instant};

use soma::InstanceId;
use soma_api::{
    FacadePool,
    owners::{Resource, releasing},
    retention::{Retention, Sweep, sweep},
    volumes::VolumeClient,
};
use support::{FakeFacade, Mode, as_tenant, call};

const OWNER: &str = "wl-desktop-proof";
const VOLUME: &str = "759e3025aa11bb22cc33dd44ee55ff66";

fn identity(digit: char) -> InstanceId {
    InstanceId::new(digit.to_string().repeat(32)).expect("identity")
}

/// One facade holding the records of ended sandboxes, each of them the owner's.
fn ended(identities: &[InstanceId]) -> FacadePool<FakeFacade> {
    let mut facade = FakeFacade::new(Mode::Succeed).with_owned_volume(VOLUME, "detached");
    let sandboxes = identities.iter().map(|id| (Resource::Sandbox, id.as_str()));
    for (resource, named) in sandboxes.chain([(Resource::Volume, VOLUME)]) {
        let claimed = facade.owners.claim(resource, named, OWNER);
        claimed.expect("claim");
    }
    facade.ended = identities.to_vec();
    let mut facade = Some(facade);
    FacadePool::open(1, || facade.take().ok_or(())).expect("pool")
}

/// Works on the one facade between two sweeps.
fn with<T>(pool: &FacadePool<FakeFacade>, work: impl FnOnce(&mut FakeFacade) -> T) -> T {
    work(&mut pool.acquire_timeout(Duration::ZERO).expect("the facade"))
}

/// Sweeps once, with every ended sandbox due.
fn swept(pool: &FacadePool<FakeFacade>) -> Sweep {
    let open = || pool.acquire_timeout(Duration::ZERO).map(Box::new);
    sweep(&mut Retention::new(Duration::ZERO), &open, Instant::now()).expect("a sweep")
}

fn owner(pool: &FacadePool<FakeFacade>, of: &InstanceId) -> Option<String> {
    with(pool, |facade| {
        let owner = facade.owners.owner(Resource::Sandbox, of.as_str());
        owner.expect("owners read")
    })
}

/// Destroys the volume bound to `of`, which is then gone from the host.
fn destroy_volume(pool: &FacadePool<FakeFacade>, of: &InstanceId) {
    let id = of.as_str();
    let destroy = format!(
        r#"{{"operation_id":"{id}","instance_id":"{id}","volume_id":"{VOLUME}","request_fingerprint":"{id}{id}"}}"#
    );
    let destroy = as_tenant(OWNER, "POST", "/v1/volumes/destroy", &destroy);
    with(pool, |facade| {
        facade.owned = None;
        assert_eq!(call(facade, &destroy).0, 200);
    });
}

/// The sweep forgot the owner of an ended sandbox whose volume is still bound to it, and another
/// tenant that then took the identity shut the owner out of that volume.
#[test]
fn the_record_sweep_keeps_the_owner_a_volume_still_relies_on() {
    let id = identity('f');
    let pool = ended(std::slice::from_ref(&id));
    let nowhere = VolumeClient::at(Some("/nonexistent/soma-hostd.sock".into()));
    with(&pool, |facade| facade.volume_daemon = Some(nowhere));
    assert_eq!(swept(&pool).released, 0, "an unanswered read keeps it");
    with(&pool, |facade| facade.volume_daemon = None);
    assert_eq!(swept(&pool).released, 1);
    assert_eq!(owner(&pool, &id).as_deref(), Some(OWNER));

    destroy_volume(&pool, &id);
    assert_eq!(owner(&pool, &id), None);
}

/// The volume was destroyed while the sweep, or a create that then failed, held the identity. The
/// destroy gave up on the owner, and with the record and the volume gone nothing asked again.
#[test]
fn an_owner_a_volumes_destroy_could_not_give_back_goes_with_the_next_sweep() {
    let id = identity('e');
    let pool = ended(std::slice::from_ref(&id));
    assert_eq!(swept(&pool).released, 1);
    with(&pool, |facade| facade.ended.clear());

    let held = releasing(&id).expect("nothing else holds it");
    destroy_volume(&pool, &id);
    swept(&pool);
    assert_eq!(owner(&pool, &id).as_deref(), Some(OWNER), "still held");
    drop(held);
    swept(&pool);
    assert_eq!(owner(&pool, &id), None);
}

/// The sweep waited without end for a daemon that listens and never answers, so no record was
/// released again. It waits once, and what needs no answer is released all the same.
#[cfg(target_os = "linux")]
#[test]
fn a_host_daemon_that_never_answers_costs_a_sweep_one_bounded_read() {
    use rustix::net::{
        AddressFamily, SocketAddrUnix, SocketFlags, SocketType, accept_with, bind, listen,
        socket_with,
    };
    let socket = std::env::temp_dir().join(format!("soma-silent-{}.sock", std::process::id()));
    let _ignored = std::fs::remove_file(&socket);
    let flags = SocketFlags::CLOEXEC | SocketFlags::NONBLOCK;
    let listener =
        socket_with(AddressFamily::UNIX, SocketType::SEQPACKET, flags, None).expect("a socket");
    bind(
        &listener,
        &SocketAddrUnix::new(&socket).expect("an address"),
    )
    .expect("bind");
    listen(&listener, 8).expect("listen");

    let pool = ended(&[identity('a'), identity('b'), identity('c')]);
    with(&pool, |facade| {
        facade.volume_daemon = Some(VolumeClient::at(Some(socket.clone())));
        let unowned = facade
            .owners
            .forget(Resource::Sandbox, identity('c').as_str());
        unowned.expect("forget");
    });
    // On its own thread, so a sweep with no bound shows up as a missing answer.
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || sender.send(swept(&pool)));
    let done = receiver.recv_timeout(Duration::from_secs(20));
    let _ignored = std::fs::remove_file(&socket);
    assert_eq!(done.expect("the sweep ended").released, 1);

    let mut asked = 0;
    while accept_with(&listener, SocketFlags::CLOEXEC).is_ok() {
        asked += 1;
    }
    assert_eq!(asked, 1);
}
