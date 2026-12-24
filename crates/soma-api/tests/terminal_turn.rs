//! Terminal calls that bound their wait for the sandbox, and terminal reads that wait.

#[allow(
    dead_code,
    reason = "each integration test uses a subset of the shared fixtures"
)]
mod support;

use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    num::NonZeroUsize,
    thread,
    time::{Duration, Instant},
};

use soma_api::{ApiError, CreateAdmission, FacadePool, serve};
use support::{Call, FIXTURE_INSTANCE_ID, FakeFacade, Mode, TerminalMode, call, identified};

fn terminal(instance: &str, operation: &str, body: &str) -> String {
    let path = format!("/v1/sandboxes/{instance}/terminal/{operation}");
    identified("POST", &path, body)
}

/// A command holds the sandbox. A read that said it would not wait for it is told the sandbox is
/// busy, by a code of its own and as retryable, and the guest is not addressed.
#[test]
fn a_terminal_call_that_bounds_its_wait_for_a_busy_sandbox_is_told_to_retry() {
    let mut facade = FakeFacade::new(Mode::Succeed);
    facade.terminal = TerminalMode::TurnHeld;

    let (status, body) = call(
        &mut facade,
        &terminal(
            FIXTURE_INSTANCE_ID,
            "read",
            r#"{"wait_ms":1000,"turn_wait_ms":0}"#,
        ),
    );

    assert_eq!(status, 429);
    assert_eq!(body["error"]["code"], "turn_busy");
    assert_eq!(body["error"]["retryable"], true);
    assert!(!facade.calls.contains(&Call::Terminal));

    // Every operation takes the bound, not only a read.
    let (status, body) = call(
        &mut facade,
        &terminal(
            FIXTURE_INSTANCE_ID,
            "write",
            r#"{"input":"bHMK","turn_wait_ms":250}"#,
        ),
    );
    assert_eq!((status, &body["error"]["code"]), (429, &"turn_busy".into()));

    // A call that states no bound waits as it always has, which this facade answers at once.
    let (status, _) = call(&mut facade, &terminal(FIXTURE_INSTANCE_ID, "close", ""));
    assert_eq!(status, 200);
}

#[test]
fn a_turn_wait_longer_than_a_terminal_call_may_wait_is_refused() {
    let mut facade = FakeFacade::new(Mode::Succeed);
    let (status, body) = call(
        &mut facade,
        &terminal(FIXTURE_INSTANCE_ID, "read", r#"{"turn_wait_ms":60001}"#),
    );
    assert_eq!(status, 400);
    assert_eq!(body["error"]["code"], "invalid_input");
    assert!(facade.calls.is_empty());
}

const WORKERS: usize = 4;
const READ_WAIT: Duration = Duration::from_millis(1_500);

/// The real accept loop over a pool of `WORKERS` facades whose terminals are open and silent.
fn service_with_silent_terminals() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind a loopback port");
    let address = listener.local_addr().expect("bound address").to_string();
    let pool = FacadePool::open(WORKERS, || {
        let mut facade = FakeFacade::new(Mode::Succeed);
        let opened = call(
            &mut facade,
            &terminal(FIXTURE_INSTANCE_ID, "open", r#"{"columns":80,"rows":24}"#),
        );
        assert_eq!(opened.0, 200);
        facade.terminal = TerminalMode::Silent;
        Ok::<_, ()>(facade)
    })
    .expect("open the pool");
    let open_facade = move || {
        pool.acquire_timeout(Duration::from_millis(200))
            .ok_or(ApiError::new(
                503,
                "runtime_busy",
                "no facade is free",
                true,
            ))
    };
    let admission = CreateAdmission::new(NonZeroUsize::MIN).with_workers(WORKERS);
    thread::spawn(move || serve(&listener, open_facade, &admission));
    address
}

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

/// One idle terminal per worker, each on its own sandbox and each waiting for output. Before the
/// bound on waiting reads they held every facade between them, and any other request on the host
/// was refused `503 runtime_busy` for as long as the terminals stayed open.
#[test]
fn idle_terminals_waiting_for_output_leave_facades_for_other_requests() {
    let address = service_with_silent_terminals();
    let body = format!(r#"{{"wait_ms":{}}}"#, READ_WAIT.as_millis());
    let started = Instant::now();
    let readers: Vec<_> = (0..WORKERS)
        .map(|index| {
            let instance = format!("{:032x}", 0xa0 + index);
            let (address, read) = (address.clone(), terminal(&instance, "read", &body));
            thread::spawn(move || exchange(&address, &read))
        })
        .collect();
    thread::sleep(Duration::from_millis(300));

    let path = format!("/v1/sandboxes/{FIXTURE_INSTANCE_ID}");
    let inspected = exchange(&address, &identified("GET", &path, ""));
    assert!(inspected.starts_with("HTTP/1.1 200"), "{inspected}");

    // Every read is still answered as a read that waited and saw nothing.
    for reader in readers {
        let answered = reader.join().expect("a read completes");
        assert!(answered.starts_with("HTTP/1.1 200"), "{answered}");
        assert!(answered.contains(r#""byte_length":0"#), "{answered}");
        assert!(answered.contains(r#""ended":false"#), "{answered}");
    }
    assert!(started.elapsed() >= READ_WAIT, "a read did not wait");
}
