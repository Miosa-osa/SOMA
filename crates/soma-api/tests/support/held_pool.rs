//! The real accept loop on a pool whose first facades are held, so a test can fill its places.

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
    time::Duration,
};

use soma_api::{ApiError, CreateAdmission, serve};

use super::{FakeFacade, Mode};

/// The pool size the service shares out, and what one sandbox may have in flight in it.
pub const WORKERS: usize = 8;
pub const SANDBOX_SHARE: usize = 4;

pub struct Service {
    pub address: String,
    /// One message for each request that has its place and is held on its facade.
    held: Receiver<()>,
}

/// Starts the real accept loop on a loopback port with a create limit of one.
///
/// Each of the first `waiting` facades the service opens waits for one signal on `release`, so the
/// request that opened it holds its admission place for as long as the test wants it held. Every
/// later facade opens at once.
pub fn service_with_one_create_place(waiting: usize, release: Receiver<()>) -> Service {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind a loopback port");
    let address = listener.local_addr().expect("bound address").to_string();
    let waiting = AtomicUsize::new(waiting);
    let release = Mutex::new(release);
    let (holding, held) = channel();
    let open_facade = move || {
        let waits = waiting
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |left| {
                left.checked_sub(1)
            })
            .is_ok();
        // Only the facades that wait take this lock, so it holds up no other one.
        if waits {
            let _ignored = holding.send(());
            let _ignored = release.lock().expect("release lock").recv();
        }
        Ok::<_, ApiError>(FakeFacade::new(Mode::Succeed))
    };
    let admission = CreateAdmission::new(NonZeroUsize::MIN).with_workers(WORKERS);
    thread::spawn(move || serve(&listener, open_facade, &admission));
    Service { address, held }
}

/// Sends one request on its own connection and returns the raw response.
pub fn exchange(address: &str, raw: &str) -> String {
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

pub fn status(response: &str) -> u16 {
    response
        .split(' ')
        .nth(1)
        .and_then(|code| code.parse().ok())
        .expect("a status line")
}

/// Sends `request` on `count` connections at once, and returns when each of them has its place and
/// is held inside the service.
pub fn in_flight(
    service: &Service,
    request: &str,
    count: usize,
) -> Vec<thread::JoinHandle<String>> {
    let waiting = (0..count)
        .map(|_| {
            let (address, request) = (service.address.clone(), request.to_owned());
            thread::spawn(move || exchange(&address, &request))
        })
        .collect();
    for _ in 0..count {
        service
            .held
            .recv_timeout(Duration::from_secs(20))
            .expect("the request is held on a facade");
    }
    waiting
}
