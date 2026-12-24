//! Who may take, replace and remove the name a machine host is reached by.

use std::os::unix::net::UnixListener;

use super::{ONE, TWO, abandoned, instance};
use crate::backend::kvm::host::{HostFailure, channel};

/// A lookup's refused connect proves nothing by the time it could unlink: a new host may have
/// bound the name in between, and the unlink would remove the only way to reach it.
#[test]
fn a_lookup_never_removes_a_name_and_the_next_host_to_bind_it_replaces_it() {
    let directory = tempfile::tempdir().expect("a temporary directory");
    let socket = channel::socket_path(directory.path(), &instance(ONE));
    abandoned::abandon(UnixListener::bind(&socket).expect("a socket to abandon"));

    assert!(matches!(
        channel::connect(directory.path(), &instance(ONE)),
        Err(HostFailure::Absent)
    ));
    assert!(
        socket.exists(),
        "the lookup that found it dead left the name"
    );

    let host = channel::bind(&socket).expect("the next host replaces the dead name");
    // The stale lookup, were it to act now, would be acting on this host's socket.
    assert!(channel::connect(directory.path(), &instance(ONE)).is_ok());
    assert!(host.accept().is_ok(), "the new host is the one reached");
}

/// Two hosts that both found the name dead must not both replace it: the second would unlink the
/// socket the first had just bound, and each would believe it holds the Instance.
///
/// The test plays the first host and holds the directory's lock as one does. The second has by
/// then seen the dead name, and must look again once it has the lock instead of acting on that.
#[test]
fn a_host_that_saw_a_dead_name_looks_again_under_the_lock_before_it_replaces_it() {
    let directory = tempfile::tempdir().expect("a temporary directory");
    let socket = channel::socket_path(directory.path(), &instance(ONE));
    abandoned::abandon(UnixListener::bind(&socket).expect("a socket to abandon"));

    let lock = std::fs::File::open(directory.path()).expect("the socket directory");
    lock.lock().expect("the first host's turn");
    let (first, second) = std::thread::scope(|scope| {
        let second = scope.spawn(|| channel::bind(&socket));
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(!second.is_finished(), "the second host waits its turn");
        std::fs::remove_file(&socket).expect("the first host replaces the dead name");
        let first = UnixListener::bind(&socket).expect("and binds its own");
        drop(lock);
        (first, second.join().expect("the second host"))
    });

    assert!(second.is_err(), "the second host finds the first answering");
    first.set_nonblocking(true).expect("nonblocking");
    while first.accept().is_ok() {}
    let _caller = channel::connect(directory.path(), &instance(ONE)).expect("reached");
    assert!(
        first.accept().is_ok(),
        "and the name still leads to the first"
    );
}

/// A host removes only the name that is still its own socket.
#[test]
fn a_host_that_stops_leaves_a_name_another_host_took() {
    let directory = tempfile::tempdir().expect("a temporary directory");
    let socket = channel::socket_path(directory.path(), &instance(ONE));
    let first = channel::bind(&socket).expect("the first host binds");
    // Another process's host took the name after this one's was removed from under it.
    std::fs::remove_file(&socket).expect("the name is removed from under the host");
    let successor = UnixListener::bind(&socket).expect("a successor binds the name");

    channel::unbind(&socket, &first);
    assert!(
        socket.exists(),
        "the successor's name survives the first host's exit"
    );
    let _caller = channel::connect(directory.path(), &instance(ONE)).expect("reached");
    assert!(successor.accept().is_ok());

    let own = channel::socket_path(directory.path(), &instance(TWO));
    let host = channel::bind(&own).expect("a host binds");
    channel::unbind(&own, &host);
    assert!(!own.exists(), "a host's own name goes when it stops");
}

/// The release of an Instance removes the name its killed host left, and no other: a host that
/// bound the name in the meantime answers, and is the only way to its machine.
#[test]
fn a_release_removes_a_dead_name_and_never_a_name_a_host_answers_on() {
    let directory = tempfile::tempdir().expect("a temporary directory");
    let socket = channel::socket_path(directory.path(), &instance(ONE));
    abandoned::abandon(UnixListener::bind(&socket).expect("a socket to abandon"));
    channel::forget_abandoned(&socket);
    assert!(!socket.exists(), "a name nothing listens on is removed");

    let host = channel::bind(&socket).expect("a host binds the name");
    channel::forget_abandoned(&socket);
    let _caller = channel::connect(directory.path(), &instance(ONE)).expect("still reached");
    assert!(host.accept().is_ok());
}
