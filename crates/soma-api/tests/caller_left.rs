//! What the listener does for a client that ends its connection while its request still waits.

#[allow(
    dead_code,
    reason = "each integration test uses a subset of the shared fixtures"
)]
mod support;

use std::{
    io::Write as _,
    net::{TcpListener, TcpStream},
    num::NonZeroUsize,
    sync::{Mutex, mpsc::channel},
    thread,
    time::{Duration, Instant},
};

use soma_api::{ApiError, CreateAdmission, serve};
use support::{FIXTURE_INSTANCE_ID, FakeFacade, Mode, identified};

/// The engine asks this of a command that waits for its sandbox, and drops one whose caller left.
#[test]
fn a_waiting_command_learns_that_its_client_ended_the_connection() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind a loopback port");
    let address = listener.local_addr().expect("bound address");
    let (waits, waiting) = channel();
    let (left, leaving) = channel();
    let hooks = Mutex::new(Some((waits, left)));
    let open_facade = move || {
        let mut facade = FakeFacade::new(Mode::Succeed);
        let (waits, left) = hooks.lock().expect("hooks").take().expect("one request");
        facade.command_running = Some(Box::new(move |caller| {
            let caller = caller.expect("the listener says who asked");
            waits.send(caller.is_gone()).expect("the test waits");
            let started = Instant::now();
            while !caller.is_gone() && started.elapsed() < Duration::from_secs(10) {
                thread::sleep(Duration::from_millis(20));
            }
            left.send(caller.is_gone()).expect("the test waits");
        }));
        Ok::<_, ApiError>(facade)
    };
    let admission = CreateAdmission::new(NonZeroUsize::MIN);
    thread::spawn(move || serve(&listener, open_facade, &admission));

    let path = format!("/v1/sandboxes/{FIXTURE_INSTANCE_ID}/commands");
    let command = identified("POST", &path, r#"{"executable":"/bin/true"}"#);
    let mut client = TcpStream::connect(address).expect("connect");
    client.write_all(command.as_bytes()).expect("send");
    let long = Duration::from_secs(20);
    assert_eq!(waiting.recv_timeout(long), Ok(false), "it holds on");
    drop(client);
    assert_eq!(leaving.recv_timeout(long), Ok(true), "it left");
}
