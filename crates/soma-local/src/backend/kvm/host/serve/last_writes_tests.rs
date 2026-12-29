//! What a machine that ends without its caller having asked for it is given first.

use std::{
    ffi::OsStr,
    net::Shutdown,
    os::unix::net::UnixStream,
    sync::mpsc::channel,
    thread,
    time::{Duration, Instant},
};

use soma::CleanupMethod;
use soma_jail::ControlSocket;
use soma_vmm::control::Request;

use super::*;
use crate::backend::kvm::{Role, held::Held, host, jailed::Jailed, lifecycle::Live};

const SOON: Duration = Duration::from_secs(20);

/// The machine was killed where it stood, and what its guest had not written yet was lost.
#[test]
fn a_host_that_leaves_by_itself_asks_its_guest_to_write_first() {
    let directory = tempfile::tempdir().expect("directory");
    let mut request = host::tests::launch_wire(true);
    request.socket = channel::socket_path(directory.path(), &request.instance_id);
    let listener = channel::bind(&request.socket).expect("the host binds its name");
    let closing = listener.try_clone().expect("a second handle");
    let (supervisor, far) = ControlSocket::pair().expect("pair");
    let worker = ControlSocket::adopt(far);
    let (left, leaving) = channel();
    thread::spawn(move || {
        let mut backend = KvmBackend::owned_as(Role::MachineHost, None, Some(OsStr::new("off")))
            .expect("a backend that registers nothing");
        let held = Held::Jailed(Box::new(Jailed::for_test(supervisor)));
        backend.live = Some(Live::for_test(&request.instance_id, held));
        let mut restart = |_: &mut KvmBackend, _| false;
        let machine = (&request, &mut restart as restart::Restart<'_>);
        let ended = answer_until_released(&listener, &request.socket, &mut backend, machine);
        left.send(ended).expect("the test is waiting");
    });

    // The idle end and a listener that is gone leave the loop the same way.
    UnixStream::from(OwnedFd::from(closing))
        .shutdown(Shutdown::Both)
        .expect("shut down");

    let asked = worker.receive(4096, SOON).expect("the worker is asked");
    assert!(matches!(Request::decode(&asked), Ok(Request::Stop(_))));
    assert!(
        leaving.recv_timeout(Duration::from_millis(200)).is_err(),
        "the host waits for the guest's answer"
    );
    drop(worker);
    assert_eq!(leaving.recv_timeout(SOON), Ok(RELEASED));
}

/// The guest is hostile: one that never answers must not keep its machine.
#[test]
fn a_guest_that_never_answers_is_ended_when_its_time_is_over() {
    let (supervisor, _silent) = ControlSocket::pair().expect("pair");
    let given = Duration::from_millis(200);
    let began = Instant::now();

    let method = Jailed::for_test(supervisor).release(Force::AfterLastWrites(given), None);

    assert_eq!(method.ok(), Some(CleanupMethod::Forced));
    assert!(began.elapsed() >= given && began.elapsed() < SOON);
}
