use std::{
    io::{Read as _, Write as _},
    net::{Shutdown, TcpListener, TcpStream},
    os::unix::net::UnixStream,
    sync::mpsc,
    thread,
};

use super::*;

const LONG: Duration = Duration::from_secs(10);

/// A running relay: the caller's far end, the guest's far end, and word of the relay's end.
fn relaying(drain: Duration) -> (UnixStream, TcpStream, mpsc::Receiver<()>) {
    let (caller, near) = UnixStream::pair().expect("pair");
    let listener = TcpListener::bind("127.0.0.1:0").expect("listener");
    let dialled = TcpStream::connect(listener.local_addr().expect("address")).expect("dial");
    let (guest, _) = listener.accept().expect("accept");
    caller.set_read_timeout(Some(LONG)).expect("bound");
    guest.set_read_timeout(Some(LONG)).expect("bound");
    let (ended, over) = mpsc::channel();
    thread::spawn(move || {
        relay(&near, &dialled, drain, || {});
        drop((near, dialled));
        let _ignored = ended.send(());
    });
    (caller, guest, over)
}

/// More than a relay holds, and no more than its caller's socket does.
fn payload() -> Vec<u8> {
    (0..100_000_u32).map(|n| (n % 251) as u8).collect()
}

/// Sends until every buffer on the way has been full for a while, and answers how much that was.
fn fill(caller: &mut UnixStream) -> usize {
    caller.set_nonblocking(true).expect("nonblocking");
    let (mut sent, mut full) = (0, 0);
    while full < 20 {
        if let Ok(count) = caller.write(&[0; 16 * 1024]) {
            sent += count;
            full = 0;
        } else {
            full += 1;
            thread::sleep(Duration::from_millis(5));
        }
    }
    sent
}

#[test]
fn each_side_can_end_what_it_sends_and_still_receive_all_of_the_answer() {
    for caller_first in [true, false] {
        let (mut caller, mut guest, over) = relaying(LONG);
        let (request, answer) = (b"the last word".to_vec(), payload());
        let mut got = (Vec::new(), Vec::new());
        if caller_first {
            caller.write_all(&request).expect("request");
            caller.shutdown(Shutdown::Write).expect("end");
            guest.read_to_end(&mut got.0).expect("the caller's end");
            guest.write_all(&answer).expect("answer");
            drop(guest);
            caller.read_to_end(&mut got.1).expect("the guest's end");
        } else {
            guest.write_all(&request).expect("request");
            guest.shutdown(Shutdown::Write).expect("end");
            caller.read_to_end(&mut got.0).expect("the guest's end");
            caller.write_all(&answer).expect("answer");
            drop(caller);
            guest.read_to_end(&mut got.1).expect("the caller's end");
        }
        assert!(got == (request, answer), "caller first: {caller_first}");
        over.recv_timeout(LONG).expect("both directions ended");
    }
}

#[test]
fn a_guest_that_reads_nothing_does_not_outlast_its_caller() {
    let (mut caller, guest, over) = relaying(Duration::from_millis(200));
    fill(&mut caller);
    drop(caller);
    over.recv_timeout(LONG).expect("the relay left");
    drop(guest);
}

#[test]
fn what_a_caller_sent_before_it_left_reaches_a_guest_that_reads_it_later() {
    let (mut caller, mut guest, over) = relaying(LONG);
    // The guest has a backlog of its own that nobody will read, so the caller leaves as one
    // whose client vanished does.
    guest.write_all(b"unread").expect("the guest speaks");
    caller.write_all(&payload()).expect("the last bytes");
    drop(caller);
    thread::sleep(Duration::from_millis(100));
    let mut got = Vec::new();
    guest.read_to_end(&mut got).expect("the caller's end");
    assert!(got == payload(), "{} bytes arrived", got.len());
    drop(guest);
    over.recv_timeout(LONG).expect("the relay left");
}

/// Bytes the relay leaves unread, or that arrive once it has closed, reset the guest's connection,
/// and then most of the backlog never arrives.
#[test]
fn a_guest_that_keeps_talking_receives_all_that_a_caller_sent_before_it_left() {
    let (mut caller, mut guest, over) = relaying(LONG);
    let sent = fill(&mut caller);
    drop(caller);
    // Behind a full socket the relay has the caller's last bytes yet to pass on.
    let mut got = 0;
    let mut block = [0; 16 * 1024];
    loop {
        guest.write_all(b"progress").expect("the guest speaks");
        match guest.read(&mut block).expect("the caller's bytes") {
            0 => break,
            count => got += count,
        }
    }
    assert_eq!(got, sent);
    over.recv_timeout(Duration::from_millis(100))
        .expect_err("the guest has not ended its side");
    drop(guest);
    over.recv_timeout(LONG).expect("the relay left");
}

#[test]
fn a_guest_that_vanishes_ends_the_tunnel_of_a_caller_that_does_nothing() {
    let (mut caller, mut guest, over) = relaying(LONG);
    caller.write_all(b"never read").expect("write");
    guest.write_all(b"last").expect("the guest speaks");
    // A close with bytes unread resets the connection.
    while guest.peek(&mut [0]).expect("the caller's bytes arrive") == 0 {}
    drop(guest);
    over.recv_timeout(LONG).expect("the relay left");
    let mut got = Vec::new();
    let _ended = caller.read_to_end(&mut got);
    assert_eq!(got, b"last");
}
