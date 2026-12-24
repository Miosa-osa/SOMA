use std::{
    net::TcpStream,
    os::unix::net::UnixStream,
    thread,
    time::{Duration, Instant},
};

use super::{pump, pump_blocking};

/// The client end holds what it was handed until it is flushed, as a TLS end does with what its
/// socket did not take. The guest then waits for an answer, so nothing else would push it out.
#[tokio::test]
async fn the_last_bytes_of_a_message_reach_a_client_whose_end_buffers() {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    let (mut client, client_end) = tokio::io::duplex(1024);
    let (mut guest, guest_end) = tokio::net::UnixStream::pair().expect("pair");
    let tunnel = tokio::spawn(async move {
        let client_end = tokio::io::BufStream::new(client_end);
        pump(
            client_end,
            guest_end,
            Duration::from_secs(30),
            || {},
            || true,
        )
        .await;
    });
    guest.write_all(b"ready").await.expect("guest writes");
    let mut got = [0_u8; 5];
    tokio::time::timeout(Duration::from_secs(10), client.read_exact(&mut got))
        .await
        .expect("the message arrives while the tunnel is open")
        .expect("read");
    assert_eq!(&got, b"ready");
    tunnel.abort();
}

/// Bytes that go unreported leave the sandbox's idle timer behind the traffic, so a sandbox with a
/// short idle timeout can be ended with its tunnel in use.
#[tokio::test]
async fn every_message_is_reported_however_soon_it_follows_the_last() {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    let (mut client, client_end) = tokio::io::duplex(1024);
    let (mut guest, guest_end) = tokio::net::UnixStream::pair().expect("pair");
    let (report, mut reported) = tokio::sync::mpsc::unbounded_channel();
    let tunnel = tokio::spawn(async move {
        let touch = || {
            let _heard = report.send(());
        };
        pump(
            client_end,
            guest_end,
            Duration::from_secs(30),
            touch,
            || true,
        )
        .await;
    });
    for message in ["the first bytes", "a message right after them", "the last"] {
        guest.write_all(b"x").await.expect("guest writes");
        client.read_exact(&mut [0_u8]).await.expect("it arrives");
        tokio::time::timeout(Duration::from_secs(5), reported.recv())
            .await
            .expect(message);
    }
    tunnel.abort();
}

#[test]
fn the_blocking_pump_ends_when_the_guest_ends_and_reports_every_byte() {
    use std::{
        io::{Read, Write},
        net::TcpListener,
    };
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let address = listener.local_addr().expect("address");
    let (guest_end, mut guest) = UnixStream::pair().expect("pair");
    let server = thread::spawn(move || {
        let (client, _) = listener.accept().expect("accept");
        pump_blocking(&client, &guest_end, Duration::from_secs(30));
    });
    let mut client = TcpStream::connect(address).expect("connect");
    client.write_all(b"hello").expect("write");
    let mut got = [0_u8; 5];
    guest.read_exact(&mut got).expect("guest reads");
    assert_eq!(&got, b"hello");
    guest.write_all(b"world").expect("guest writes");
    let mut back = [0_u8; 5];
    client.read_exact(&mut back).expect("client reads");
    assert_eq!(&back, b"world");
    drop(guest);
    let mut rest = Vec::new();
    client.read_to_end(&mut rest).expect("EOF");
    assert!(rest.is_empty());
    server.join().expect("pump ends once the guest has");
}

#[test]
fn the_blocking_pump_ends_an_idle_tunnel() {
    use std::net::TcpListener;
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let address = listener.local_addr().expect("address");
    let (guest_end, _guest) = UnixStream::pair().expect("pair");
    let server = thread::spawn(move || {
        let (client, _) = listener.accept().expect("accept");
        let started = Instant::now();
        pump_blocking(&client, &guest_end, Duration::from_secs(2));
        started.elapsed()
    });
    let _client = TcpStream::connect(address).expect("connect");
    let took = server.join().expect("pump ends");
    assert!(
        took >= Duration::from_secs(2) && took < Duration::from_secs(6),
        "{took:?}"
    );
}

#[test]
fn the_blocking_pump_ends_a_tunnel_whose_client_never_reads() {
    use std::{io::Write as _, net::TcpListener};
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let address = listener.local_addr().expect("address");
    let (guest_end, mut guest) = UnixStream::pair().expect("pair");
    let (ended, pump_ended) = std::sync::mpsc::channel();
    thread::spawn(move || {
        let (client, _) = listener.accept().expect("accept");
        pump_blocking(&client, &guest_end, Duration::from_secs(2));
        ended.send(()).expect("the test waits");
    });
    let _client = TcpStream::connect(address).expect("connect");
    // The guest sends until the pump closes its end.
    thread::spawn(move || {
        let block = vec![0_u8; 64 * 1024];
        while guest.write_all(&block).is_ok() {}
    });
    pump_ended
        .recv_timeout(Duration::from_secs(20))
        .expect("a client that reads nothing does not hold the tunnel");
}

/// Both faces run this pump, so the blocking one speaks for the two.
#[test]
fn a_guest_that_ends_its_side_first_still_receives_the_rest() {
    use std::{
        io::{Read as _, Write as _},
        net::{Shutdown, TcpListener},
    };
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let address = listener.local_addr().expect("address");
    let (guest_end, mut guest) = UnixStream::pair().expect("pair");
    let server = thread::spawn(move || {
        let (client, _) = listener.accept().expect("accept");
        pump_blocking(&client, &guest_end, Duration::from_secs(30));
    });
    let mut client = TcpStream::connect(address).expect("connect");
    guest.write_all(b"send it").expect("the guest asks");
    guest.shutdown(Shutdown::Write).expect("and is done");
    let mut asked = Vec::new();
    client.read_to_end(&mut asked).expect("the guest's end");
    assert_eq!(asked, b"send it");
    let sent = vec![7_u8; 1024 * 1024];
    let (mut writer, outgoing) = (client, sent.clone());
    let writer = thread::spawn(move || writer.write_all(&outgoing).map(|()| writer));
    let mut got = vec![0_u8; sent.len()];
    guest.read_exact(&mut got).expect("the client's bytes");
    assert!(got.iter().all(|byte| *byte == 7));
    drop(writer.join().expect("writer").expect("write"));
    assert_eq!(guest.read(&mut [0]).expect("the client's end"), 0);
    server.join().expect("the pump ends once both have");
}

/// Neither end says more than that it ended its side: the host keeps its end open for a guest that
/// only stopped sending, and a client that is gone closed as one that awaits its answer does.
#[tokio::test(start_paused = true)]
async fn silence_after_either_side_ended_does_not_hold_the_tunnel() {
    use tokio::io::AsyncWriteExt as _;
    for client_ends in [true, false] {
        let (mut client, client_end) = tokio::io::duplex(1024);
        let (mut guest, guest_end) = tokio::net::UnixStream::pair().expect("pair");
        if client_ends {
            client.shutdown().await.expect("the client ends its side");
        } else {
            guest.shutdown().await.expect("the guest ends its side");
        }
        let started = tokio::time::Instant::now();
        pump(
            client_end,
            guest_end,
            Duration::from_secs(600),
            || {},
            || true,
        )
        .await;
        let took = started.elapsed();
        assert!(
            took >= Duration::from_secs(60) && took < Duration::from_secs(90),
            "client ends: {client_ends}, {took:?}"
        );
    }
}
