use std::{
    io::{BufRead, BufReader, Write as _},
    net::{Shutdown, TcpListener, TcpStream},
};

use super::*;

fn instance() -> InstanceId {
    InstanceId::new("89db112753324c3e890ef78b74381aa5").expect("instance")
}

/// A host that answers one tunnel call by connecting to `target`, or by refusing it.
fn fake_host(directory: &Path, target: Option<std::net::SocketAddr>, refusal: TunnelFailure) {
    channel::prepare_directory(directory).expect("directory");
    let listener = channel::bind(&channel::socket_path(directory, &instance())).expect("bind");
    thread::spawn(move || {
        let (mut caller, _) = listener.accept().expect("accept");
        let mut line = String::new();
        BufReader::new(caller.try_clone().expect("clone"))
            .read_line(&mut line)
            .expect("call");
        assert!(line.contains("tunnel"), "{line}");
        let Some(target) = target else {
            channel::write_line(&mut caller, &Answer::TunnelRefused(refusal)).expect("answer");
            return;
        };
        let guest = TcpStream::connect(target).expect("guest");
        channel::write_line(&mut caller, &Answer::Tunneled).expect("answer");
        // Bytes sent right behind the answer line must reach the caller's stream.
        caller.write_all(b"banner").expect("banner");
        relay::relay(&caller, &guest, DRAIN, || {});
    });
}

fn echo_server() -> std::net::SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").expect("listener");
    let address = listener.local_addr().expect("address");
    thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept");
        let mut buffer = [0_u8; 1024];
        loop {
            match stream.read(&mut buffer) {
                Ok(0) | Err(_) => return,
                Ok(count) => {
                    if stream.write_all(&buffer[..count]).is_err() {
                        return;
                    }
                }
            }
        }
    });
    address
}

#[test]
fn a_tunnel_carries_bytes_both_ways_and_loses_none_behind_the_answer_line() {
    let directory = tempfile::tempdir().expect("directory");
    fake_host(
        directory.path(),
        Some(echo_server()),
        TunnelFailure::Unavailable,
    );
    let mut stream = open_tunnel(directory.path(), &instance(), 9223).expect("tunnel");
    let mut banner = [0_u8; 6];
    stream.read_exact(&mut banner).expect("banner");
    assert_eq!(&banner, b"banner");
    stream.write_all(b"ping").expect("write");
    let mut echoed = [0_u8; 4];
    stream.read_exact(&mut echoed).expect("echo");
    assert_eq!(&echoed, b"ping");
    // Closing the caller's end closes the guest's: the echo server reads end of stream.
    stream.shutdown(Shutdown::Both).expect("shutdown");
}

/// One tunnel call as the serve loop hands it over, with the host's request deadline on it.
fn serve_to(relays: &Relays, guest: std::net::SocketAddr) -> UnixStream {
    let (client, host) = UnixStream::pair().expect("host connection");
    host.set_read_timeout(Some(Duration::from_millis(40)))
        .and_then(|()| host.set_write_timeout(Some(Duration::from_millis(40))))
        .and_then(|()| client.set_read_timeout(Some(Duration::from_secs(10))))
        .expect("deadlines");
    let dial = || Ok(OwnedFd::from(TcpStream::connect(guest).expect("dial")));
    relays.serve(host, dial, &Arc::default(), Instant::now());
    client
}

fn answer(client: &mut UnixStream) -> Answer {
    let line = read_exact_line(client).expect("an answer line");
    serde_json::from_slice(&line).expect("an answer")
}

#[test]
fn the_host_request_deadline_does_not_close_an_idle_or_a_blocked_tunnel() {
    let mut client = serve_to(&Relays::default(), echo_server());
    assert!(matches!(answer(&mut client), Answer::Tunneled));
    let mut response = [0_u8; 4];
    client.write_all(b"ping").expect("first write");
    client.read_exact(&mut response).expect("first echo");
    assert_eq!(&response, b"ping");

    thread::sleep(Duration::from_millis(150));
    client
        .write_all(b"pong")
        .expect("write after request deadline");
    client
        .read_exact(&mut response)
        .expect("echo after request deadline");
    assert_eq!(&response, b"pong");

    // More than the sockets hold, and nobody reads for longer than the deadline.
    let sent = vec![7_u8; 16 * 1024 * 1024];
    let (mut writer, outgoing) = (client.try_clone().expect("clone"), sent.clone());
    let writer = thread::spawn(move || writer.write_all(&outgoing));
    thread::sleep(Duration::from_millis(150));
    let mut echoed = vec![0_u8; sent.len()];
    client.read_exact(&mut echoed).expect("the whole echo");
    assert!(echoed.iter().all(|byte| *byte == 7));
    writer.join().expect("writer").expect("write");
}

#[test]
fn a_host_relays_so_many_tunnels_and_has_a_place_again_when_one_ends() {
    let guest = TcpListener::bind("127.0.0.1:0").expect("listener");
    let address = guest.local_addr().expect("address");
    // Every connection is kept until its caller's end arrives, and only then closed.
    thread::spawn(move || {
        for stream in guest.incoming() {
            let mut stream = stream.expect("accept");
            thread::spawn(move || std::io::copy(&mut stream, &mut std::io::sink()));
        }
    });
    let relays = Relays::default();
    let open = || {
        let mut client = serve_to(&relays, address);
        let answer = answer(&mut client);
        (client, answer)
    };
    let mut held: Vec<_> = (0..MAX_RELAYS).map(|_| open()).collect();
    assert!(held.iter().all(|(_, got)| matches!(got, Answer::Tunneled)));
    let refused = open().1;
    assert!(matches!(
        refused,
        Answer::TunnelRefused(TunnelFailure::Limit)
    ));
    // The guest sends nothing, so only the caller's end tells the relay to leave.
    held.pop();
    let waited = Instant::now();
    while !matches!(open().1, Answer::Tunneled) {
        assert!(waited.elapsed() < Duration::from_secs(10), "no place");
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn a_caller_that_only_reads_hears_that_its_guest_was_replaced() {
    let relays = Relays::default();
    let mut client = serve_to(&relays, echo_server());
    assert!(matches!(answer(&mut client), Answer::Tunneled));

    relays.end_all();

    assert_eq!(client.read(&mut [0_u8; 1]).expect("end of the stream"), 0);
}

#[test]
fn a_refusal_is_the_typed_failure_and_no_stream() {
    for failure in [
        TunnelFailure::PortNotAllowed,
        TunnelFailure::NoNetwork,
        TunnelFailure::Unreachable,
        TunnelFailure::Limit,
    ] {
        let directory = tempfile::tempdir().expect("directory");
        fake_host(directory.path(), None, failure);
        assert_eq!(
            open_tunnel(directory.path(), &instance(), 22).err(),
            Some(failure)
        );
    }
}

#[test]
fn a_host_that_is_not_there_is_not_found() {
    let directory = tempfile::tempdir().expect("directory");
    assert_eq!(
        open_tunnel(directory.path(), &instance(), 9223).err(),
        Some(TunnelFailure::NotFound)
    );
}

#[test]
fn an_endless_answer_line_is_refused_rather_than_buffered() {
    let (mut near, mut far) = UnixStream::pair().expect("pair");
    thread::spawn(move || {
        let _ = far.write_all(&vec![b'x'; MAX_ANSWER * 2]);
    });
    assert_eq!(read_exact_line(&mut near), None);
}
