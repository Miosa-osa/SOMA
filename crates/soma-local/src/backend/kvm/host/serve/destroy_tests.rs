//! Immediate `DELETE` right after launch must release cleanly and never leave `machine-host`
//! stalled in `unix_accept`.

use std::{ffi::OsStr, process::Command, sync::mpsc::channel, thread, time::Duration};

use soma::SandboxLiveness;
use soma_jail::ControlSocket;

use super::*;
use crate::backend::kvm::{
    Role, held::Held, host, identity::LaunchIdentity, jailed::Jailed, lifecycle::Live,
    runtime::Ownership, runtime::tests::host::Host,
};

/// Launches a serve loop registered with a real `soma-hostd` daemon and immediately invokes
/// `host::cleanup` with zero `exec` or file calls beforehand.
fn immediate_destroy_with_hostd(forced: bool, pre_serve_delay: Duration) {
    let daemon = Host::serve();
    // Hold many resolved `Ownership` handles simultaneously (standing in for a multi-worker
    // `soma-api` facade pool) to prove they never starve `machine-host` release calls.
    let facade_pool: Vec<Ownership> = (0..64)
        .map(|_| Ownership::resolve(Some(OsStr::new(daemon.socket()))).expect("facade ownership"))
        .collect();
    let observer =
        Ownership::resolve(Some(OsStr::new(daemon.socket()))).expect("observer ownership");

    let directory = tempfile::tempdir().expect("directory");
    let mut request = host::tests::launch_wire(true);
    request.socket = channel::socket_path(directory.path(), &request.instance_id);
    let instance = request.instance_id.clone();

    let mut worker = Command::new("sleep").arg("60").spawn().expect("worker");
    let pid = i32::try_from(worker.id()).expect("pid");

    let listener = channel::bind(&request.socket).expect("bind host socket");
    let daemon_socket = daemon.socket().to_path_buf();
    let (left, leaving) = channel();
    let (registered_tx, registered_rx) = channel();

    let serve_thread = thread::spawn(move || {
        // Drop the peer end immediately so graceful stop (`forced = false`) sees EOF instead of
        // waiting out the full 535s `STOP_CEILING` against an unresponding mock socket.
        let (supervisor, far) = ControlSocket::pair().expect("pair");
        drop(far);
        let mut backend = KvmBackend::owned_as(
            Role::MachineHost,
            Some(daemon_socket.into_os_string()),
            None,
        )
        .expect("machine-host backend");
        let launch_id = LaunchIdentity::derive(&request.instance_id).expect("identity");
        backend
            .ownership
            .register(&request.instance_id, launch_id)
            .expect("register with soma-hostd");
        let held = Held::Jailed(Box::new(Jailed::for_test_with_pid(supervisor, Some(pid))));
        backend.live = Some(Live::for_test(&request.instance_id, held));
        registered_tx.send(()).expect("signal ready");

        if !pre_serve_delay.is_zero() {
            thread::sleep(pre_serve_delay);
        }

        let mut restart = |_: &mut KvmBackend, _| false;
        let machine = (&request, &mut restart as restart::Restart<'_>);
        let ended = answer_until_released(&listener, &request.socket, &mut backend, machine);
        left.send(ended).expect("send exit code");
    });

    registered_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("machine registered");
    assert!(observer.is_live(&instance));

    host::cleanup(directory.path(), &instance, forced)
        .expect("immediate DELETE must complete cleanly");

    assert_eq!(
        leaving.recv_timeout(Duration::from_secs(10)),
        Ok(RELEASED),
        "machine-host must exit cleanly instead of stalling in unix_accept"
    );
    serve_thread.join().expect("serve thread joined");
    assert_eq!(
        host::liveness(directory.path(), &instance),
        SandboxLiveness::Absent
    );
    assert!(
        !observer.is_live(&instance),
        "soma-hostd ownership must be released"
    );
    let _killed = worker.kill();
    let _reaped = worker.wait();
    drop(facade_pool);
}

#[test]
fn immediate_destroy_after_launch_with_zero_execs_never_stalls_in_accept() {
    immediate_destroy_with_hostd(false, Duration::ZERO);
    immediate_destroy_with_hostd(true, Duration::ZERO);
}

#[test]
fn immediate_destroy_queued_during_launch_warm_completes_and_exits() {
    immediate_destroy_with_hostd(true, Duration::from_millis(50));
}
