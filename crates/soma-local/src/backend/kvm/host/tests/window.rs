//! An egress window is shut on time whatever the host's serve loop is doing.
//!
//! The broker is a closure here and the machine is absent, which is the point: nothing below may
//! need the thread that serves the machine. The host's own socket is bound and never accepted
//! from, which is what a host running a long command looks like to a caller.

use std::{
    os::unix::net::{UnixListener, UnixStream},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use super::{ONE, TWO, abandoned, channel, instance};
use crate::{
    EgressSetFailure, EgressSetOutcome, EgressSetRequest,
    backend::kvm::{
        egress::Deny,
        host::{
            self,
            window::{self, Watch},
            wire::{Answer, Call},
        },
    },
};

pub(super) const OPEN: EgressSetRequest = EgressSetRequest {
    open: true,
    dns: true,
};
pub(super) const CLOSED: EgressSetRequest = EgressSetRequest {
    open: false,
    dns: false,
};
pub(super) const OPENED: EgressSetOutcome = EgressSetOutcome {
    open: true,
    dns: true,
    changed: true,
};
pub(super) const DENIED: EgressSetOutcome = EgressSetOutcome {
    open: false,
    dns: false,
    changed: true,
};

/// A broker that counts the denies it is asked for and refuses the first `failing` of them.
pub(super) fn broker(failing: usize) -> (Deny, Arc<AtomicUsize>) {
    let asked = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&asked);
    let deny: Deny = Box::new(move || {
        if counted.fetch_add(1, Ordering::SeqCst) < failing {
            Err(EgressSetFailure::Unavailable)
        } else {
            Ok(DENIED)
        }
    });
    (deny, asked)
}

fn eventually(what: &str, holds: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !holds() {
        assert!(Instant::now() < deadline, "{what}");
        thread::sleep(Duration::from_millis(5));
    }
}

/// The reviewer's case: a window is open, a command is running, and the caller's close arrives.
/// The host's socket is never accepted from, so a close sent there would wait out its ceiling.
#[test]
fn a_close_is_answered_while_the_host_serves_a_command() {
    let directory = tempfile::tempdir().expect("directory");
    let id = instance(ONE);
    let socket = channel::socket_path(directory.path(), &id);
    let _busy = channel::bind(&socket).expect("the host's own socket");
    let (deny, asked) = broker(0);
    let watch = Watch::start(&socket, &id, Some(deny));
    assert_eq!(watch.change(OPEN, || Ok(OPENED)), Ok(OPENED));
    assert!(watch.due().is_some(), "an open window has a deadline");

    let began = Instant::now();
    let closed = host::set_egress(directory.path(), &id, CLOSED);

    assert_eq!(closed, Ok(DENIED));
    assert_eq!(asked.load(Ordering::SeqCst), 1);
    assert!(began.elapsed() < Duration::from_secs(30));
    assert!(watch.due().is_none(), "a shut window has none");
    // The door shuts and does nothing else: not for another Instance, and never an open.
    let other = Call::SetEgress {
        instance_id: instance(TWO),
        request: CLOSED,
    };
    let knocked = window::knock(directory.path(), &id, &other, Duration::from_secs(5));
    assert!(matches!(
        knocked,
        Some(Ok(Answer::EgressRefused(EgressSetFailure::NotFound)))
    ));
    let open = Call::SetEgress {
        instance_id: id.clone(),
        request: OPEN,
    };
    let knocked = window::knock(directory.path(), &id, &open, Duration::from_secs(5));
    assert!(matches!(knocked, Some(Ok(Answer::Refused(_)))));
    assert_eq!(asked.load(Ordering::SeqCst), 1);

    // Once the host is gone so is the door, and the name is free for the next host.
    drop(watch);
    assert!(!window::door_path(&socket).exists());
}

/// The door serves one caller at a time, so one that never finishes its request must not keep the
/// next one's close out, however it spaces its bytes and however many it has.
#[test]
fn a_caller_that_does_not_finish_its_request_is_not_waited_for() {
    use std::io::Write as _;

    // More bytes than a deny can have: the door has heard enough and hangs up at once.
    let directory = tempfile::tempdir().expect("directory");
    let id = instance(ONE);
    let socket = channel::socket_path(directory.path(), &id);
    let (deny, _asked) = broker(0);
    let _watch = Watch::start(&socket, &id, Some(deny));
    let mut long = UnixStream::connect(window::door_path(&socket)).expect("the door");
    let refused = long.write_all(&vec![b' '; 4 << 20]);
    assert!(refused.is_err(), "the door does not read on");
    assert_eq!(host::set_egress(directory.path(), &id, CLOSED), Ok(DENIED));

    // A byte now and then: every read succeeds, and all of them together have one limit.
    let (listening, mut slow) = UnixStream::pair().expect("a connection");
    let dripping = thread::spawn(move || {
        while slow.write_all(b" ").is_ok() {
            thread::sleep(Duration::from_millis(5));
        }
    });
    let (heard, hearing) = std::sync::mpsc::channel();
    thread::spawn(move || {
        let within = Duration::from_millis(100);
        let call = channel::hear::<Call>(&listening, within, u64::MAX);
        drop(listening);
        heard.send(call.is_none())
    });
    assert_eq!(hearing.recv_timeout(Duration::from_secs(10)), Ok(true));
    dripping.join().expect("the slow caller is hung up on");
}

/// No caller, no request, no serve loop: the host's own deadline shuts the window, and a deny
/// the broker did not confirm is asked for again until it is.
#[test]
fn a_window_nobody_closes_is_shut_at_the_hosts_deadline() {
    let directory = tempfile::tempdir().expect("directory");
    let id = instance(ONE);
    let socket = channel::socket_path(directory.path(), &id);
    let (deny, asked) = broker(1);
    let watch = Watch::with_ceiling(&socket, &id, Some(deny), Duration::from_millis(50));

    assert_eq!(watch.change(OPEN, || Ok(OPENED)), Ok(OPENED));
    assert_eq!(asked.load(Ordering::SeqCst), 0, "not before its time");

    eventually("the deny is asked for until the broker confirms it", || {
        asked.load(Ordering::SeqCst) == 2 && watch.due().is_none()
    });
    // Nothing is owed once it landed, so nothing more is asked.
    thread::sleep(Duration::from_millis(100));
    assert_eq!(asked.load(Ordering::SeqCst), 2);
}

/// A change the broker did not confirm may have opened the egress, so the host denies it without
/// being asked again; one refused before the broker was asked owes nothing.
#[test]
fn a_change_the_broker_did_not_confirm_is_denied_by_the_host() {
    let directory = tempfile::tempdir().expect("directory");
    let id = instance(ONE);
    let socket = channel::socket_path(directory.path(), &id);
    let (deny, asked) = broker(0);
    let watch = Watch::start(&socket, &id, Some(deny));

    let refused = watch.change(OPEN, || Err(EgressSetFailure::NotFound));
    assert_eq!(refused, Err(EgressSetFailure::NotFound));
    assert!(watch.due().is_none());

    let unconfirmed = watch.change(OPEN, || Err(EgressSetFailure::Unavailable));
    assert_eq!(unconfirmed, Err(EgressSetFailure::Unavailable));
    eventually("the unconfirmed open is denied", || {
        asked.load(Ordering::SeqCst) == 1 && watch.due().is_none()
    });
}

/// An open that waited behind a command until its caller gave up must not be performed when the
/// command ends: the caller has recorded the window as shut, and nothing would close it.
#[test]
fn an_open_whose_caller_stopped_waiting_leaves_the_egress_denied() {
    let directory = tempfile::tempdir().expect("directory");
    let id = instance(ONE);
    let socket = channel::socket_path(directory.path(), &id);
    let (deny, asked) = broker(0);
    let watch = Watch::start(&socket, &id, Some(deny));

    // Gone before the host read the request: the broker is not asked to open.
    let (mut host_end, caller) = UnixStream::pair().expect("a connection");
    drop(caller);
    let flipped = AtomicUsize::new(0);
    watch.answer(&mut host_end, OPEN, || {
        flipped.fetch_add(1, Ordering::SeqCst);
        Ok(OPENED)
    });
    assert_eq!(flipped.load(Ordering::SeqCst), 0);
    assert!(watch.due().is_none());

    // Gone while the broker was opening: the answer reaches nobody, so the window is shut.
    let (mut host_end, caller) = UnixStream::pair().expect("a connection");
    watch.answer(&mut host_end, OPEN, || {
        drop(caller);
        Ok(OPENED)
    });
    assert_eq!(asked.load(Ordering::SeqCst), 1);
    assert!(watch.due().is_none());

    // A caller that is still there is answered, and its window has a deadline.
    let (mut host_end, caller) = UnixStream::pair().expect("a connection");
    watch.answer(&mut host_end, OPEN, || Ok(OPENED));
    let mut reader = std::io::BufReader::new(caller);
    assert!(matches!(
        channel::read_line::<Answer>(&mut reader),
        Some(Answer::EgressSet(OPENED))
    ));
    assert!(watch.due().is_some());
}

/// A host that could not shut a window out of turn opens none, and opens again once it can.
#[test]
fn a_host_with_no_door_opens_nothing() {
    let directory = tempfile::tempdir().expect("directory");
    let id = instance(ONE);
    let socket = channel::socket_path(directory.path(), &id);
    // The door's name still answers, as the previous host's does until it has let go of it.
    let previous = UnixListener::bind(window::door_path(&socket)).expect("the name");
    let (deny, _asked) = broker(0);
    let watch = Watch::start(&socket, &id, Some(deny));
    let flipped = AtomicUsize::new(0);
    let open = || {
        flipped.fetch_add(1, Ordering::SeqCst);
        Ok(OPENED)
    };

    assert_eq!(watch.change(OPEN, open), Err(EgressSetFailure::Unavailable));
    assert_eq!(
        flipped.load(Ordering::SeqCst),
        0,
        "the broker was not asked"
    );
    // A close is never refused for it.
    assert_eq!(watch.change(CLOSED, || Ok(DENIED)), Ok(DENIED));

    abandoned::abandon(previous);
    assert_eq!(watch.change(OPEN, open), Ok(OPENED));
    assert_eq!(host::set_egress(directory.path(), &id, CLOSED), Ok(DENIED));
}

/// A host built before the door has none. A close for its machine is sent to the host's own
/// socket, as it always was, instead of being reported as a sandbox that is not there.
#[test]
fn a_close_for_a_host_without_a_door_goes_to_the_hosts_socket() {
    let directory = tempfile::tempdir().expect("directory");
    let id = instance(ONE);
    let listener = UnixListener::bind(channel::socket_path(directory.path(), &id)).expect("bind");
    let old_host = thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("a caller");
        let mut reader = std::io::BufReader::new(stream.try_clone().expect("clone"));
        let call = channel::read_line::<Call>(&mut reader).expect("a call");
        channel::write_line(&mut stream, &Answer::EgressSet(DENIED)).expect("write");
        call
    });

    assert_eq!(host::set_egress(directory.path(), &id, CLOSED), Ok(DENIED));
    assert!(matches!(
        old_host.join().expect("host"),
        Call::SetEgress { request, .. } if request == CLOSED
    ));
}
