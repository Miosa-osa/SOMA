//! A jailed worker that dies with nobody asking, seen through the serve loop.
//!
//! The worker is a `sleep` the test starts: what the loop and its watcher know of a worker is a
//! child process and how it ended.

use std::{
    ffi::OsStr,
    io::Write as _,
    os::unix::net::UnixStream,
    process::Command,
    sync::mpsc::{Receiver, channel},
    thread,
};

use soma::{InstanceId, SandboxLiveness};
use soma_jail::ControlSocket;

use super::*;
use crate::backend::kvm::{Role, held::Held, host, jailed::Jailed, lifecycle::Live};

/// Said in place of the loop's end when it asked for the machine to be started again.
const ASKED_AGAIN: i32 = -1;

/// Runs the serve loop over a machine held by what `jailed` makes, and says when it ended.
fn serving(
    directory: &Path,
    keep_alive: bool,
    jailed: impl FnOnce(ControlSocket) -> Jailed + Send + 'static,
) -> (InstanceId, Receiver<i32>) {
    let mut request = host::tests::launch_wire(true);
    request.keep_alive = keep_alive;
    serving_launch(directory, request, jailed)
}

/// The same, over a machine that `request` launched.
fn serving_launch(
    directory: &Path,
    mut request: LaunchWire,
    jailed: impl FnOnce(ControlSocket) -> Jailed + Send + 'static,
) -> (InstanceId, Receiver<i32>) {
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
        let asked = left.clone();
        let mut restart = |_: &mut KvmBackend, _| {
            asked.send(ASKED_AGAIN).expect("the test is waiting");
            false
        };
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

    // Lines that say what is not so, as those meant for another host of this name do. A host of
    // an earlier build sends the last two.
    let socket = channel::socket_path(directory.path(), &instance);
    for line in [
        r#""worker_ended""#,
        r#"{"guest_ended":{"reboot":true}}"#,
        r#"{"guest_ended":{"reboot":false}}"#,
    ] {
        let mut stray = UnixStream::connect(&socket).expect("the host serves");
        writeln!(stray, "{line}").expect("written");
    }
    // Longer than several looks of the watcher.
    assert!(
        leaving.recv_timeout(Duration::from_millis(300)).is_err(),
        "the worker lives, so its host stays"
    );
    assert!(!guest_end::shutdown_marker(&socket).exists());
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

/// A restart boots the Generation alone, so a machine that was given a saved disk is ended and
/// not brought back without it.
#[test]
fn only_a_machine_that_was_given_no_saved_disk_is_started_again() {
    let created = || host::tests::launch_wire(true);
    let mut restored = created();
    restored.checkpoint = Some(restored.operation_id.clone());
    let mut resumed = created();
    resumed.resume = Some("/suspended".into());
    for (request, expected) in [
        (created(), ASKED_AGAIN),
        (restored, RELEASED),
        (resumed, RELEASED),
    ] {
        let directory = tempfile::tempdir().expect("directory");
        let status = soma_vmm::sandbox::guest_end::status(GuestEnd::Reboot);
        let mut worker = Command::new("sh")
            .args(["-c", &format!("exit {status}")])
            .spawn()
            .expect("a worker");
        let pid = i32::try_from(worker.id()).expect("a pid");
        let (_instance, leaving) = serving_launch(directory.path(), request, move |socket| {
            Jailed::for_test_with_pid(socket, Some(pid))
        });
        assert_eq!(leaving.recv_timeout(Duration::from_secs(20)), Ok(expected));
        if expected == ASKED_AGAIN {
            assert_eq!(leaving.recv_timeout(Duration::from_secs(20)), Ok(RELEASED));
        }
        worker.wait().expect("reaped");
    }
}

/// A power-off is told from a lost machine by the marker, which is there once the host is not.
#[test]
fn a_host_whose_guest_powered_off_leaves_its_marker() {
    let directory = tempfile::tempdir().expect("directory");
    let status = soma_vmm::sandbox::guest_end::status(GuestEnd::PowerOff);
    let mut worker = Command::new("sh")
        .args(["-c", &format!("exit {status}")])
        .spawn()
        .expect("a worker");
    let pid = i32::try_from(worker.id()).expect("a pid");
    let (instance, leaving) = serving(directory.path(), true, move |socket| {
        Jailed::for_test_with_pid(socket, Some(pid))
    });
    assert_eq!(leaving.recv_timeout(Duration::from_secs(20)), Ok(RELEASED));
    let socket = channel::socket_path(directory.path(), &instance);
    assert!(guest_end::shutdown_marker(&socket).exists());
    worker.wait().expect("reaped");
}

/// A machine whose worker runs and gave no answer is refused, and reading it does not end it. No
/// request takes it for absent, because it still has to be destroyed.
#[test]
fn an_inspection_leaves_a_running_machine_that_stopped_answering() {
    let directory = tempfile::tempdir().expect("directory");
    let (instance, leaving) = serving(directory.path(), true, |socket| {
        let mut jailed = Jailed::for_test(socket);
        jailed.poison(BackendFailureKind::Unavailable);
        jailed
    });

    for _again in 0..2 {
        assert!(matches!(
            host::inspect(directory.path(), &instance),
            Err(host::HostFailure::Refused(BackendFailureKind::Unavailable))
        ));
    }
    assert_eq!(
        host::liveness(directory.path(), &instance),
        SandboxLiveness::Live
    );
    let (directory_path, asked) = (directory.path(), &instance);
    let operation = host::tests::launch_wire(true).operation_id;
    assert_eq!(
        host::pause(directory_path, asked),
        Err(crate::PauseFailure::Unavailable)
    );
    assert_eq!(
        host::resume(directory_path, asked),
        Err(crate::PauseFailure::Unavailable)
    );
    assert_eq!(
        host::checkpoint(directory_path, asked, &operation, None),
        Err(crate::CheckpointFailure::Unconfirmed)
    );
    assert_eq!(
        host::resize(
            directory_path,
            asked,
            crate::ResizeRequest::default(),
            false
        ),
        Err(crate::ResizeFailure::Unavailable)
    );
    let egress = |open| crate::EgressSetRequest { open, dns: false };
    assert_eq!(
        host::set_egress(directory_path, asked, egress(true)),
        Err(crate::EgressSetFailure::Unavailable)
    );
    // A close is looked at, and this machine has no window to close.
    assert_eq!(
        host::set_egress(directory_path, asked, egress(false)),
        Err(crate::EgressSetFailure::NotWindowed)
    );
    assert!(leaving.try_recv().is_err(), "the host keeps the machine");
    assert!(host::cleanup(directory.path(), &instance, false).is_ok());
    assert_eq!(leaving.recv_timeout(Duration::from_secs(20)), Ok(RELEASED));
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

/// Run by [`a_host_out_of_descriptors_keeps_its_machine`] in a process of its own, because the
/// limit it lowers is the whole process's.
#[test]
#[ignore = "leaves the process it runs in no descriptors"]
fn descriptors_run_out_under_a_serving_host() {
    use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};

    let directory = tempfile::tempdir().expect("directory");
    let (instance, leaving) = serving(directory.path(), true, Jailed::for_test);
    assert!(host::inspect(directory.path(), &instance).is_ok());
    // The host may already hold a descriptor for its next connection, so it is given one.
    let socket = channel::socket_path(directory.path(), &instance);
    let caller = UnixStream::connect(&socket).expect("the host serves");

    let usual = getrlimit(Resource::Nofile);
    let none = Rlimit {
        current: Some(3),
        ..usual
    };
    setrlimit(Resource::Nofile, none).expect("lowered");
    drop(caller);
    let stayed = leaving.recv_timeout(Duration::from_millis(300)).is_err();
    setrlimit(Resource::Nofile, usual).expect("raised");

    assert!(stayed, "the machine is healthy, so its host stays");
    assert!(host::inspect(directory.path(), &instance).is_ok());
}

#[test]
fn a_host_out_of_descriptors_keeps_its_machine() {
    let ran = Command::new(std::env::current_exe().expect("this test binary"))
        .args(["--ignored", "descriptors_run_out_under_a_serving_host"])
        .output()
        .expect("a process of its own");
    let said = String::from_utf8_lossy(&ran.stdout);
    assert!(ran.status.success() && said.contains("1 passed"), "{said}");
}

#[path = "destroy_tests.rs"]
mod destroy_tests;
