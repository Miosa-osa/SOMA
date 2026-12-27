//! What a restarted caller learns about a command whose caller died (ADR 0117).

use std::{os::unix::net::UnixListener, sync::mpsc, thread};

use soma::{
    BackendFailureKind, CommandEnd, EffectiveNetwork, MachineState, ObservationUnavailable,
};

use super::{ONE, channel, instance};
use crate::backend::kvm::{
    KvmBackend,
    host::{Role, transport, wire::Answer, wire::Call},
};

fn hosted(directory: &std::path::Path) -> KvmBackend {
    KvmBackend::owned_as(
        Role::Hosted(directory.to_path_buf()),
        None,
        Some("off".as_ref()),
    )
    .expect("a backend")
}

/// The host is still in the command when the question is asked, so the answer comes after its end.
#[test]
fn a_host_answers_for_an_abandoned_command_only_once_it_has_ended() {
    let directory = tempfile::tempdir().expect("tempdir");
    let id = instance(ONE);
    let listener =
        UnixListener::bind(channel::socket_path(directory.path(), &id)).expect("bind a host");
    let (taken, command_taken) = mpsc::channel();
    let (end, command_ends) = mpsc::channel::<()>();
    let ended = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let host_ended = std::sync::Arc::clone(&ended);
    let host = thread::spawn(move || {
        let hear = |stream: &std::os::unix::net::UnixStream| {
            channel::read_line::<Call>(&mut std::io::BufReader::new(stream))
        };
        let (command, _) = listener.accept().expect("the command");
        assert!(matches!(hear(&command), Some(Call::Execute { .. })));
        taken.send(()).expect("the test waits");
        command_ends.recv().expect("the command ends");
        host_ended.store(true, std::sync::atomic::Ordering::SeqCst);
        let (mut question, _) = listener.accept().expect("the question");
        assert!(matches!(hear(&question), Some(Call::Inspect { .. })));
        let answer = Answer::Inspected {
            state: MachineState::Ready,
            network: EffectiveNetwork::unavailable(ObservationUnavailable::NotVerified),
        };
        channel::write_line(&mut question, &answer).expect("the answer");
    });
    let long = std::time::Duration::from_secs(30);
    let call = Call::Execute {
        instance_id: id.clone(),
        program: b"/bin/true".to_vec(),
        arguments: Vec::new(),
        timeout_ms: 1_000,
        max_output_bytes: 1,
    };
    let caller = transport::open(directory.path(), &id, &call, long, long).expect("sent");
    command_taken.recv().expect("the host runs the command");
    drop(caller);

    let asking = thread::spawn({
        let mut backend = hosted(directory.path());
        move || backend.command_end(&instance(ONE))
    });
    thread::sleep(std::time::Duration::from_millis(200));
    assert!(!asking.is_finished(), "nothing is known before the end");
    end.send(()).expect("the host waits");

    assert_eq!(asking.join().expect("the question"), CommandEnd::Ended);
    assert!(ended.load(std::sync::atomic::Ordering::SeqCst));
    host.join().expect("the host");
}

#[test]
fn a_host_that_refuses_or_is_gone_proves_nothing() {
    let directory = tempfile::tempdir().expect("tempdir");
    let id = instance(ONE);
    let mut backend = hosted(directory.path());
    assert_eq!(backend.command_end(&id), CommandEnd::Unknown);

    let listener =
        UnixListener::bind(channel::socket_path(directory.path(), &id)).expect("bind a host");
    let host = thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("the question");
        let heard = channel::read_line::<Call>(&mut std::io::BufReader::new(&stream));
        assert!(matches!(heard, Some(Call::Inspect { .. })));
        let refused = Answer::Refused(BackendFailureKind::Unavailable.into());
        channel::write_line(&mut stream, &refused).expect("the refusal");
    });
    assert_eq!(backend.command_end(&id), CommandEnd::Unknown);
    host.join().expect("the host");
}
