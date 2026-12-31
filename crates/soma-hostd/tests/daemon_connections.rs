//! One connection is held for as long as its client lives, so the daemon cannot serve it on the
//! accept loop.
//!
//! A machine host registers with the Host Runtime and then holds that connection for as long as
//! it owns its machine, so the first machine host to register would take the daemon away from
//! every other client behind it, including the machine hosts that start next.

#![cfg(target_os = "linux")]

mod support;

use std::{
    sync::{Arc, Barrier, mpsc},
    thread,
    time::Duration,
};

use soma_hostd::{Request, client::HostClient, daemon, daemon::DaemonError};

use support::{client, harness, limits};

/// How long a client waits for a reply before this test calls the daemon starved.
const PATIENCE: Duration = Duration::from_secs(10);

#[test]
fn a_held_connection_does_not_take_the_daemon_from_the_next_client() {
    let harness = harness(limits(2, 6));
    let directory = tempfile::tempdir().expect("a scratch directory");
    let socket = directory.path().join("allocator.sock");
    client::daemon_on(&harness.runtime, &harness.volumes, &socket);

    // The first client is answered and then holds its connection, which is what a machine host
    // does for as long as it owns its machine.
    let held = client::connect(&socket);
    held.call(&Request::Reconcile)
        .expect("the first client is answered");

    // The second one asks on its own thread, so a daemon held by the first shows up as a missing
    // answer rather than as a hung test.
    let (sender, receiver) = mpsc::channel();
    let asking = socket.clone();
    let _asker = thread::spawn(move || {
        let client = client::connect(&asking);
        let _ = sender.send(client.call(&Request::Reconcile));
    });
    let answered = receiver.recv_timeout(PATIENCE);
    assert!(
        answered.is_ok(),
        "a client that connected behind a held connection was never answered"
    );
    assert!(
        answered.expect("an answer").is_ok(),
        "the second client received a reply"
    );
    // `held` stays alive to the end of the test: the assertion above is exactly the case where a
    // connected client is not the client being served.
    drop(held);
}

#[test]
fn a_second_daemon_never_takes_the_socket_of_one_that_still_answers() {
    let harness = harness(limits(2, 6));
    let directory = tempfile::tempdir().expect("a scratch directory");
    let socket = directory.path().join("allocator.sock");
    client::daemon_on(&harness.runtime, &harness.volumes, &socket);

    // A daemon that took the path would serve forever, so it is started on its own thread.
    let (sender, receiver) = mpsc::channel();
    let (runtime, volumes, path) = (
        harness.runtime.clone(),
        harness.volumes.clone(),
        socket.clone(),
    );
    let _second = thread::spawn(move || sender.send(daemon::serve(&runtime, &volumes, &path)));
    assert_eq!(
        receiver
            .recv_timeout(PATIENCE)
            .expect("the second daemon gave up"),
        Err(DaemonError::Bind(libc::EADDRINUSE))
    );
    let after = client::connect(&socket).call(&Request::Reconcile);
    assert!(after.is_ok(), "the first daemon still answers on its path");

    // What a dead daemon left behind answers nobody, and is replaced.
    let stale = directory.path().join("stale.sock");
    drop(std::os::unix::net::UnixListener::bind(&stale).expect("a listener that then dies"));
    client::daemon_on(&harness.runtime, &harness.volumes, &stale);
    assert!(client::connect(&stale).call(&Request::Reconcile).is_ok());
}

#[test]
fn a_daemon_still_starting_on_a_path_keeps_it() {
    let harness = harness(limits(2, 6));
    let directory = tempfile::tempdir().expect("a scratch directory");
    let socket = directory.path().join("allocator.sock");
    // A daemon that has not reached `listen` yet answers nobody, exactly as a dead one, and
    // holds only the lock of its path.
    let starting = std::fs::File::create(directory.path().join("allocator.sock.lock"))
        .expect("the lock file of the path");
    starting.try_lock().expect("the path is locked");
    drop(std::os::unix::net::UnixListener::bind(&socket).expect("a name nobody listens on"));

    let (sender, receiver) = mpsc::channel();
    let (runtime, volumes, path) = (
        harness.runtime.clone(),
        harness.volumes.clone(),
        socket.clone(),
    );
    let _second = thread::spawn(move || sender.send(daemon::serve(&runtime, &volumes, &path)));
    assert_eq!(
        receiver
            .recv_timeout(PATIENCE)
            .expect("the second daemon gave up"),
        Err(DaemonError::Bind(libc::EADDRINUSE))
    );
    assert!(socket.exists(), "the name of the starting daemon is kept");

    // The kernel releases the lock when its holder dies, and the path is then free to take.
    drop(starting);
    client::daemon_on(&harness.runtime, &harness.volumes, &socket);
    assert!(client::connect(&socket).call(&Request::Reconcile).is_ok());
}

#[test]
fn a_burst_of_concurrent_clients_above_the_old_backlog_is_all_answered() {
    let harness = harness(limits(2, 6));
    let directory = tempfile::tempdir().expect("a scratch directory");
    let socket = directory.path().join("allocator.sock");
    client::daemon_on(&harness.runtime, &harness.volumes, &socket);

    let burst = 64;
    let barrier = Arc::new(Barrier::new(burst));
    let mut joins = Vec::with_capacity(burst);
    for index in 0..burst {
        let barrier = Arc::clone(&barrier);
        let path = socket.clone();
        joins.push(thread::spawn(move || {
            barrier.wait();
            let client = HostClient::connect(&path)
                .unwrap_or_else(|error| panic!("burst client {index} connect failed: {error}"));
            client
                .call(&Request::Reconcile)
                .unwrap_or_else(|error| panic!("burst client {index} call failed: {error}"));
        }));
    }
    for join in joins {
        join.join().expect("burst client completed");
    }
}
