#[allow(
    dead_code,
    reason = "each integration test uses a subset of the shared fixtures"
)]
mod support;

use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    num::NonZeroUsize,
    sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
        mpsc::{Receiver, channel},
    },
    thread,
    time::{Duration, Instant},
};

use soma_api::{ApiError, CreateAdmission, serve};
use support::{FIXTURE_INSTANCE_ID, FakeFacade, Mode, anonymous, identified};

/// The pool size the service shares out, and what one sandbox may have in flight in it.
const WORKERS: usize = 8;
const SANDBOX_SHARE: usize = 4;

/// Starts the real accept loop on a loopback port with a create limit of one.
///
/// Each of the first `waiting` facades the service opens waits for one signal on `release`, so the
/// request that opened it holds its admission place for as long as the test wants it held. Every
/// later facade opens at once.
fn service_with_one_create_place(waiting: usize, release: Receiver<()>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind a loopback port");
    let address = listener.local_addr().expect("bound address").to_string();
    let waiting = AtomicUsize::new(waiting);
    let release = Mutex::new(release);
    let open_facade = move || {
        let waits = waiting
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |left| {
                left.checked_sub(1)
            })
            .is_ok();
        // Only the facades that wait take this lock, so it holds up no other one.
        if waits {
            let _ignored = release.lock().expect("release lock").recv();
        }
        Ok::<_, ApiError>(FakeFacade::new(Mode::Succeed))
    };
    let admission = CreateAdmission::new(NonZeroUsize::MIN).with_workers(WORKERS);
    thread::spawn(move || serve(&listener, open_facade, &admission));
    address
}

/// Sends one request on its own connection and returns the raw response.
fn exchange(address: &str, raw: &str) -> String {
    let mut stream = TcpStream::connect(address).expect("connect");
    let closing = raw.replacen(
        "host: localhost\r\n",
        "host: localhost\r\nconnection: close\r\n",
        1,
    );
    stream.write_all(closing.as_bytes()).expect("send");
    let mut response = String::new();
    stream.read_to_string(&mut response).expect("receive");
    response
}

fn status(response: &str) -> u16 {
    response
        .split(' ')
        .nth(1)
        .and_then(|code| code.parse().ok())
        .expect("a status line")
}

fn create() -> String {
    identified("POST", "/v1/sandboxes", r#"{"image":"node:22"}"#)
}

#[test]
fn a_create_over_the_limit_is_refused_at_once_and_other_routes_still_serve() {
    let (release, held) = channel();
    let address = service_with_one_create_place(1, held);

    // The first create takes the only place and waits inside the service.
    let first = {
        let address = address.clone();
        thread::spawn(move || exchange(&address, &create()))
    };
    thread::sleep(Duration::from_millis(100));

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

#[test]
fn a_sandbox_with_its_share_of_requests_waiting_refuses_the_next_but_can_still_be_stopped() {
    let (release, held) = channel();
    let address = service_with_one_create_place(SANDBOX_SHARE, held);
    let path = format!("/v1/sandboxes/{FIXTURE_INSTANCE_ID}");
    let command = identified(
        "POST",
        &format!("{path}/commands"),
        r#"{"executable":"/bin/true"}"#,
    );

    let waiting: Vec<_> = (0..SANDBOX_SHARE)
        .map(|_| {
            let (address, command) = (address.clone(), command.clone());
            thread::spawn(move || exchange(&address, &command))
        })
        .collect();
    thread::sleep(Duration::from_millis(100));

    let refused = exchange(&address, &command);
    assert_eq!(status(&refused), 429, "{refused}");
    assert!(refused.contains(r#""code":"sandbox_busy""#), "{refused}");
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
