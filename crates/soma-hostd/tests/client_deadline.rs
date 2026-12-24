//! A bounded client gives up on a daemon that listens and never answers.
//!
//! A read whose caller can do without the answer must not wait on a daemon that is stopped,
//! deadlocked or still recovering: the socket takes the connection and the frame, and nothing
//! ever replies.

#![cfg(target_os = "linux")]
#![allow(unsafe_code)]

use std::{
    ffi::CString,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::ffi::OsStrExt,
    },
    path::Path,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use soma_hostd::{
    Request,
    client::{ClientError, HostClient},
};

/// The bound the client is given.
const LIMIT: Duration = Duration::from_millis(300);
/// How long the test waits before it calls the client hung.
const PATIENCE: Duration = Duration::from_secs(10);

/// Listens on `path` the way the daemon does and never accepts, so a client connects into the
/// queue, sends its frame, and is never answered.
fn silent_listener(path: &Path) -> OwnedFd {
    let target = CString::new(path.as_os_str().as_bytes()).expect("a path without a zero byte");
    // SAFETY: `socket` has no memory preconditions; the descriptor is checked before ownership
    // is taken.
    let raw = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC, 0) };
    assert!(raw >= 0, "a socket");
    // SAFETY: `raw` is a freshly created descriptor owned by nothing else.
    let socket = unsafe { OwnedFd::from_raw_fd(raw) };
    // SAFETY: `sockaddr_un` is a plain C aggregate for which all-zero bytes are valid.
    let mut address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    address.sun_family = libc::sa_family_t::try_from(libc::AF_UNIX).expect("a family");
    assert!(target.as_bytes().len() < address.sun_path.len());
    for (slot, byte) in address.sun_path.iter_mut().zip(target.as_bytes()) {
        *slot = libc::c_char::from_ne_bytes([*byte]);
    }
    let length = libc::socklen_t::try_from(std::mem::size_of::<libc::sockaddr_un>())
        .expect("an address length");
    // SAFETY: `address` is fully initialised and its exact size is passed.
    let bound = unsafe { libc::bind(socket.as_raw_fd(), (&raw const address).cast(), length) };
    assert_eq!(bound, 0, "bind");
    // SAFETY: `listen` only reads the descriptor.
    assert_eq!(unsafe { libc::listen(socket.as_raw_fd(), 8) }, 0, "listen");
    socket
}

#[test]
fn a_bounded_client_stops_waiting_for_a_daemon_that_never_answers() {
    let directory = tempfile::tempdir().expect("a scratch directory");
    let socket = directory.path().join("silent.sock");
    let listener = silent_listener(&socket);

    // The call runs on its own thread, so a client with no bound shows up as a missing answer
    // rather than as a hung test.
    let (sender, receiver) = mpsc::channel();
    let _caller = thread::spawn(move || {
        let started = Instant::now();
        let answer = HostClient::connect_within(&socket, LIMIT)
            .and_then(|client| client.call(&Request::VolumeStoreRead));
        let _ = sender.send((answer, started.elapsed()));
    });
    let (answer, took) = receiver
        .recv_timeout(PATIENCE)
        .expect("the bounded client returned");
    assert!(
        matches!(answer, Err(ClientError::Receive(_))),
        "no reply arrived, and the client said so: {answer:?}"
    );
    assert!(
        took >= LIMIT / 2,
        "the client waited for an answer: {took:?}"
    );
    assert!(took < LIMIT * 10, "the client kept to its bound: {took:?}");
    drop(listener);
}
