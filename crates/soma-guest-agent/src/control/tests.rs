use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::thread;
use std::time::{Duration, Instant};

use soma_guest::ControlIo;

use super::{
    CID_POLL, FIRST_CID_POLL, IoFault, StreamIo, TransportError, await_cid_with, cid_polls,
};

fn pair() -> (StreamIo<UnixStream>, UnixStream) {
    let (local, peer) = UnixStream::pair().expect("socket pair");
    (StreamIo::new(local), peer)
}

#[test]
fn complete_reads_and_writes_succeed_before_the_deadline() {
    let (mut io, mut peer) = pair();
    let deadline = Instant::now() + Duration::from_secs(5);

    io.write_all(b"hello", deadline).expect("write");
    let mut received = [0; 5];
    peer.read_exact(&mut received).expect("peer read");
    assert_eq!(&received, b"hello");

    peer.write_all(b"world").expect("peer write");
    let mut buffer = [0; 5];
    io.read_exact(&mut buffer, deadline).expect("read");
    assert_eq!(&buffer, b"world");
}

#[test]
fn an_already_elapsed_deadline_fails_without_touching_the_socket() {
    let (mut io, mut peer) = pair();
    let deadline = Instant::now()
        .checked_sub(Duration::from_millis(1))
        .expect("recent past");
    peer.write_all(b"late").expect("peer write");

    let mut buffer = [0; 4];
    assert_eq!(io.read_exact(&mut buffer, deadline), Err(IoFault::Expired));
    assert_eq!(io.write_all(b"x", deadline), Err(IoFault::Expired));
    assert_eq!(buffer, [0; 4]);
}

#[test]
fn a_silent_peer_expires_the_read_at_the_deadline() {
    let (mut io, _peer) = pair();
    let started = Instant::now();
    let deadline = started + Duration::from_millis(50);

    let mut buffer = [0; 1];
    assert_eq!(io.read_exact(&mut buffer, deadline), Err(IoFault::Expired));
    let elapsed = started.elapsed();
    assert!(
        elapsed >= Duration::from_millis(40),
        "returned too early: {elapsed:?}"
    );
    assert!(
        elapsed < Duration::from_secs(2),
        "returned too late: {elapsed:?}"
    );
}

#[test]
fn a_partial_frame_does_not_renew_the_budget() {
    let (mut io, mut peer) = pair();
    let deadline = Instant::now() + Duration::from_millis(60);
    let writer = thread::spawn(move || {
        peer.write_all(b"ab").expect("first half");
        thread::sleep(Duration::from_millis(200));
        let _ = peer.write_all(b"cd");
        peer
    });

    let mut buffer = [0; 4];
    assert_eq!(io.read_exact(&mut buffer, deadline), Err(IoFault::Expired));
    drop(writer.join().expect("writer"));
}

#[test]
fn a_closed_peer_is_an_io_failure() {
    let (mut io, peer) = pair();
    drop(peer);
    let deadline = Instant::now() + Duration::from_secs(1);

    let mut buffer = [0; 1];
    assert_eq!(io.read_exact(&mut buffer, deadline), Err(IoFault::Io));
}

#[test]
fn poison_closes_the_transport_locally_and_permanently() {
    let (mut io, mut peer) = pair();
    let deadline = Instant::now() + Duration::from_secs(1);

    io.poison();

    let mut buffer = [0; 1];
    assert_eq!(peer.read(&mut buffer).expect("peer sees end of stream"), 0);
    assert_eq!(io.read_exact(&mut buffer, deadline), Err(IoFault::Poisoned));
    assert_eq!(io.write_all(b"x", deadline), Err(IoFault::Poisoned));
}

#[test]
fn the_control_port_is_the_fixed_machine_contract_value() {
    assert_eq!(super::CONTROL_VSOCK_PORT, 0x534f_4d41);
    assert_eq!(libc::VMADDR_CID_HOST, 2);
}

#[test]
fn the_cid_wait_starts_short_and_saturates_at_the_ceiling() {
    let taken: Vec<_> = cid_polls().take(64).collect();
    assert_eq!(taken.first(), Some(&FIRST_CID_POLL));
    assert!(taken.windows(2).all(|pair| pair[0] <= pair[1]));
    assert_eq!(taken.last(), Some(&CID_POLL));
}

#[test]
fn a_stale_cid_is_retried_on_the_ladder_and_then_accepted() {
    let mut reads = [3_u32, 3, 7].into_iter();
    let mut pauses = Vec::new();
    let outcome = await_cid_with(
        7,
        Instant::now() + Duration::from_secs(5),
        || Ok(reads.next().expect("no extra read")),
        |wait| pauses.push(wait),
    );
    assert!(outcome.is_ok());
    assert_eq!(pauses, [FIRST_CID_POLL, FIRST_CID_POLL * 2]);
}

#[test]
fn a_cid_that_never_matches_fails_closed_at_the_deadline() {
    let outcome = await_cid_with(
        7,
        Instant::now(),
        || Ok(3),
        |_| panic!("an elapsed deadline must not sleep"),
    );
    assert!(matches!(outcome, Err(TransportError::CidMismatch)));
}

static IDLE_RUNS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// The agent waits up to a day for its next request, so the wait itself has to give the idle
/// work its turn, and must still deliver what arrives afterwards (SOMA#214).
#[test]
fn a_read_that_waits_runs_the_idle_work_and_still_takes_what_arrives_later() {
    let (local, mut peer) = UnixStream::pair().expect("socket pair");
    let mut io = StreamIo::new(local).while_idle(|| {
        IDLE_RUNS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    });
    let writer = thread::spawn(move || {
        thread::sleep(super::IDLE_SLICE + Duration::from_millis(200));
        peer.write_all(b"late").expect("peer write");
        peer
    });

    let mut buffer = [0; 4];
    io.read_exact(&mut buffer, Instant::now() + super::IDLE_SLICE * 10)
        .expect("the read outlives its idle slices");
    assert_eq!(&buffer, b"late");
    assert!(IDLE_RUNS.load(std::sync::atomic::Ordering::Relaxed) >= 1);
    drop(writer.join().expect("writer"));
}

struct CountingStream {
    inner: UnixStream,
    read_timeout_calls: usize,
    write_timeout_calls: usize,
}

impl Read for CountingStream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.inner.read(buf)
    }
}

impl Write for CountingStream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.inner.write(buf)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

impl super::DeadlineStream for CountingStream {
    fn set_read_timeout(&mut self, timeout: Duration) -> std::io::Result<()> {
        self.read_timeout_calls += 1;
        self.inner.set_read_timeout(Some(timeout))
    }

    fn set_write_timeout(&mut self, timeout: Duration) -> std::io::Result<()> {
        self.write_timeout_calls += 1;
        self.inner.set_write_timeout(Some(timeout))
    }

    fn close(&mut self) {
        let _ = self.inner.shutdown(std::net::Shutdown::Both);
    }
}

#[test]
fn steady_reads_and_writes_cache_socket_timeouts_instead_of_setting_each_call() {
    let (local, mut peer) = UnixStream::pair().expect("socket pair");
    let counting = CountingStream {
        inner: local,
        read_timeout_calls: 0,
        write_timeout_calls: 0,
    };
    let mut io = StreamIo::new(counting);
    let deadline = Instant::now() + Duration::from_secs(10);

    for _ in 0..32 {
        io.write_all(b"abcd", deadline).expect("write");
        let mut echo = [0_u8; 4];
        peer.read_exact(&mut echo).expect("peer read");
        peer.write_all(&echo).expect("peer write");
        let mut back = [0_u8; 4];
        io.read_exact(&mut back, deadline).expect("read");
        assert_eq!(&back, b"abcd");
    }

    assert_eq!(io.stream.read_timeout_calls, 1);
    assert_eq!(io.stream.write_timeout_calls, 1);
}
