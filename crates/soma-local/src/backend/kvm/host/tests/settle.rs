//! What a windowed machine says of its network follows what the host's watch did to it.
//!
//! The machine is a control socket nobody answers on, which is enough for a host that only
//! reports; the broker is one that answers over its real protocol.

use std::{
    cell::Cell,
    sync::atomic::Ordering,
    time::{Duration, Instant},
};

use soma::{DnsPolicy, EgressPolicy, InstanceId, Observation};
use soma_jail::ControlSocket;

use super::{
    ONE, channel, instance,
    window::{CLOSED, DENIED, OPEN, OPENED, broker},
};
use crate::{
    EgressSetFailure,
    backend::kvm::{
        KvmBackend, Role,
        held::Held,
        host::{self, window::Watch},
        jailed::Jailed,
        lifecycle::Live,
        network::{Egress, Lease, egress_broker},
    },
};

fn reported(backend: &mut KvmBackend, id: &InstanceId) -> (EgressPolicy, DnsPolicy) {
    let (_, network) = backend.inspect_resident(id).expect("a live machine");
    match (network.egress(), network.dns()) {
        (Observation::Observed(egress), Observation::Observed(dns)) => (*egress, dns.clone()),
        other => panic!("not observed: {other:?}"),
    }
}

/// The door shuts the window without the thread that holds the machine, so the machine goes on
/// describing it as open until that thread is told, which it is before the next request.
#[test]
fn a_window_the_door_shut_is_reported_shut_by_the_next_request() {
    let directory = tempfile::tempdir().expect("directory");
    let id = instance(ONE);
    let socket = channel::socket_path(directory.path(), &id);
    let broker_socket = directory.path().join("broker.sock");
    let broker = egress_broker(&broker_socket, 3);
    let (supervisor, _far) = ControlSocket::pair().expect("pair");
    let held = Held::Jailed(Box::new(Jailed::for_test(supervisor)));
    let mut backend = KvmBackend::owned_as(Role::MachineHost, None, Some("off".as_ref()))
        .expect("a backend that registers nothing");
    let mut live = Live::for_test(&id, held);
    live.windowed = true;
    live.egress = Egress::Leased(Box::new(Lease::for_test(&broker_socket)));
    backend.live = Some(live);
    let watch = Watch::start(&socket, &id, backend.egress_denier(&id));
    let shut = (EgressPolicy::Denied, DnsPolicy::Denied);
    let open = (EgressPolicy::PublicInternet, DnsPolicy::System);

    let opened = watch.change(OPEN, || backend.set_egress_resident(&id, OPEN));
    assert_eq!(opened, Ok(OPENED));
    watch.settle(&mut backend, &id);
    assert_eq!(reported(&mut backend, &id), open, "nothing was shut");

    assert_eq!(host::set_egress(directory.path(), &id, CLOSED), Ok(DENIED));
    watch.settle(&mut backend, &id);
    assert_eq!(reported(&mut backend, &id), shut);

    // The deny was seen once. It says nothing of a window opened after it.
    let opened = watch.change(OPEN, || backend.set_egress_resident(&id, OPEN));
    assert_eq!(opened, Ok(OPENED));
    watch.settle(&mut backend, &id);
    assert_eq!(reported(&mut backend, &id), open);
    broker.join().expect("an open, a deny and an open");
}

/// A restart in place puts a new machine, with a new bundle, behind the same watch and door.
#[test]
fn a_restarted_machine_is_denied_by_its_own_bundle_and_owes_nothing_for_the_last() {
    let directory = tempfile::tempdir().expect("directory");
    let id = instance(ONE);
    let socket = channel::socket_path(directory.path(), &id);
    let (first, asked_first) = broker(0);
    let watch = Watch::start(&socket, &id, Some(first));
    assert_eq!(watch.change(OPEN, || Ok(OPENED)), Ok(OPENED));
    assert!(watch.due().is_some());

    let (second, asked_second) = broker(0);
    watch.rebind(Some(second));

    assert!(watch.due().is_none(), "the new bundle starts denied");
    assert_eq!(watch.change(OPEN, || Ok(OPENED)), Ok(OPENED));
    assert!(
        watch
            .due()
            .is_some_and(|due| due > Instant::now() + Duration::from_secs(60))
    );
    assert_eq!(host::set_egress(directory.path(), &id, CLOSED), Ok(DENIED));
    assert_eq!(asked_first.load(Ordering::SeqCst), 0);
    assert_eq!(asked_second.load(Ordering::SeqCst), 1);

    // A machine that holds no window has nothing to deny.
    watch.rebind(None);
    assert_eq!(
        host::set_egress(directory.path(), &id, CLOSED),
        Err(EgressSetFailure::NotWindowed)
    );
}

/// Its opener was told how long it is open, and does not learn that the guest restarted itself.
#[test]
fn a_restarted_machine_gets_the_window_back_for_the_time_it_had_left() {
    let directory = tempfile::tempdir().expect("directory");
    let id = instance(ONE);
    let socket = channel::socket_path(directory.path(), &id);
    let watch = Watch::start(&socket, &id, Some(broker(0).0));
    assert_eq!(watch.change(OPEN, || Ok(OPENED)), Ok(OPENED));
    let end = watch.due();
    let asked = Cell::new(None);
    let restart = |closes: bool| {
        watch.rebind(Some(broker(0).0));
        if closes {
            assert_eq!(host::set_egress(directory.path(), &id, CLOSED), Ok(DENIED));
        }
        asked.set(None);
        watch.reopen(|request| {
            asked.set(Some(request));
            Ok(OPENED)
        });
    };

    // Also a second time: the window is still the same one.
    for _restart in 0..2 {
        restart(false);
        assert_eq!(asked.get(), Some(OPEN));
        assert_eq!(watch.due(), end);
    }

    // A close that comes while the guest restarts is the last word.
    restart(true);
    assert_eq!(asked.get(), None);
    assert!(watch.due().is_none());
}
