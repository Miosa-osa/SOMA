//! A jailed worker that dies with nobody asking, seen through the serve loop.
//!
//! The worker is a `sleep` the test starts: what the loop and its watcher know of a worker is a
//! child process and how it ended.

use std::{
    ffi::OsStr,
    os::unix::net::UnixStream,
    process::Command,
    sync::mpsc::{Receiver, channel},
    thread,
};

use soma::{InstanceId, SandboxLiveness};
use soma_jail::ControlSocket;

use super::*;
use crate::backend::kvm::{Role, held::Held, host, jailed::Jailed, lifecycle::Live};

/// Runs the serve loop over a machine held by what `jailed` makes, and says when it ended.
fn serving(
    directory: &Path,
    keep_alive: bool,
    jailed: impl FnOnce(ControlSocket) -> Jailed + Send + 'static,
) -> (InstanceId, Receiver<i32>) {
    let mut request = host::tests::launch_wire(true);
    request.keep_alive = keep_alive;
    request.socket = channel::socket_path(directory, &request.instance_id);
    let instance = request.instance_id.clone();
    let listener = channel::bind(&request.socket).expect("the host binds its name");
    let (left, leaving) = channel();
    thread::spawn(move || {
        let (supervisor, _far) = ControlSocket::pair().expect("pair");
        let mut backend = KvmBackend::owned_as(Role::MachineHost, None, Some(OsStr::new("off")))
            .expect("a backend that registers nothing");
        let held = Held::Jailed(Box::new(jailed(supervisor)));
        backend.live = Some(Live::for_test(&request.instance_id, held));
        let mut restart = |_: &mut KvmBackend| -> bool { panic!("no guest asked for a restart") };
        let machine = (&request, &mut restart as restart::Restart<'_>);
        let ended = answer_until_released(&listener, &request.socket, &mut backend, machine);
        left.send(ended).expect("the test is waiting");
    });
    (instance, leaving)
}

/// The loop is driven with a live worker, then with a dead one.
fn a_host_stays_for_a_live_worker_and_ends_with_a_dead_one(keep_alive: bool) {
    let directory = tempfile::tempdir().expect("directory");
    let mut worker = Command::new("sleep").arg("60").spawn().expect("a worker");
    let pid = i32::try_from(worker.id()).expect("a pid");
    let (instance, leaving) = serving(directory.path(), keep_alive, move |socket| {
        Jailed::for_test_with_pid(socket, Some(pid))
    });

    // A line that says what is not so, as one meant for another host of this name does.
    let socket = channel::socket_path(directory.path(), &instance);
    let mut stray = UnixStream::connect(socket).expect("the host serves");
    channel::write_line(&mut stray, &Call::WorkerEnded).expect("written");
    // Longer than several looks of the watcher.
    assert!(
        leaving.recv_timeout(Duration::from_millis(300)).is_err(),
        "the worker lives, so its host stays"
    );
    assert!(host::inspect(directory.path(), &instance).is_ok());

    worker.kill().expect("the worker is killed");
    assert_eq!(
        leaving.recv_timeout(Duration::from_secs(20)),
        Ok(RELEASED),
        "a host whose worker died ends by itself"
    );
    assert_eq!(
        host::liveness(directory.path(), &instance),
        SandboxLiveness::Absent
    );
    worker.wait().expect("reaped");
}

#[test]
fn a_host_ends_with_its_dead_worker() {
    a_host_stays_for_a_live_worker_and_ends_with_a_dead_one(false);
}

#[test]
fn a_host_asked_to_stay_ends_with_its_dead_worker_too() {
    a_host_stays_for_a_live_worker_and_ends_with_a_dead_one(true);
}

/// The engine reads a refused inspection and then looks for the host: one that still answered
/// would make a lost machine a failure of the host. No watcher speaks here, so the inspection
/// alone ends it.
#[test]
fn a_refused_inspection_of_a_dead_machine_returns_once_its_host_cannot_be_found() {
    let directory = tempfile::tempdir().expect("directory");
    let (instance, leaving) = serving(directory.path(), true, |socket| {
        let mut jailed = Jailed::for_test(socket);
        jailed.test_worker_alive = false;
        jailed
    });

    assert!(matches!(
        host::inspect(directory.path(), &instance),
        Err(host::HostFailure::Refused(BackendFailureKind::Unavailable))
    ));
    assert_eq!(
        host::liveness(directory.path(), &instance),
        SandboxLiveness::Absent
    );
    assert_eq!(leaving.recv_timeout(Duration::from_secs(20)), Ok(RELEASED));
}
