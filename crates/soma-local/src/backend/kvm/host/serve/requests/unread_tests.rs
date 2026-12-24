//! A caller that stays connected and reads nothing.

use std::{ffi::OsStr, io::Read as _, sync::mpsc, thread, time::Duration};

use soma_jail::ControlSocket;
use soma_vmm::control::{MAX_REQUEST_BYTES, OutputStream, Reply};

use super::*;
use crate::backend::kvm::{Role, held::Held, jailed::Jailed, lifecycle::Live};

/// A host whose name was taken kills its worker, which ends the exchange the loop waits in.
/// It ends nothing when the loop waits for a caller that asked for output, stayed connected
/// and never read any, so that wait has to end by itself for the machine to be released.
#[test]
fn a_streaming_caller_that_never_reads_does_not_hold_the_loop() {
    let (supervisor, far) = ControlSocket::pair().expect("pair");
    thread::spawn(move || {
        let worker = ControlSocket::adopt(far);
        let _request = worker.receive(MAX_REQUEST_BYTES, Duration::from_secs(10));
        let chunk = Reply::Chunk(OutputStream::Stdout, &[b'x'; 1024]).encode();
        // Far more than the caller's connection holds, and then the worker is gone.
        for _ in 0..2048 {
            if worker.send(&chunk).is_err() {
                return;
            }
        }
    });
    let instance = InstanceId::new("0123456789abcdef0123456789abcdef").expect("instance");
    let (mut caller, mut accepted) = UnixStream::pair().expect("connection");
    let call = Call::ExecuteStreaming {
        instance_id: instance.clone(),
        program: b"/bin/yes".to_vec(),
        arguments: Vec::new(),
        timeout_ms: 60_000,
        max_output_bytes: 4 << 20,
        context: crate::backend::kvm::evidence::WireContext::default(),
    };
    channel::write_line(&mut caller, &call).expect("the request");

    let (done, served) = mpsc::channel();
    thread::spawn(move || {
        let mut backend = KvmBackend::owned_as(Role::MachineHost, None, Some(OsStr::new("off")))
            .expect("a backend that registers nothing");
        let held = Held::Jailed(Box::new(Jailed::for_test(supervisor)));
        backend.live = Some(Live::for_test(&instance, held));
        let call = receive(&accepted).expect("the request");
        stream(&mut backend, &mut accepted, call);
        done.send(()).expect("the test is waiting");
    });
    assert_eq!(
        served.recv_timeout(Duration::from_secs(30)),
        Ok(()),
        "the loop must be free of a caller that takes nothing"
    );
    let mut taken = Vec::new();
    caller.read_to_end(&mut taken).expect("what was written");
    let whole = taken.split_inclusive(|byte| *byte == b'\n');
    assert!(
        whole
            .filter(|line| line.ends_with(b"\n"))
            .all(|line| matches!(serde_json::from_slice(line), Ok(Answer::Chunk { .. }))),
        "output that was cut short must not be followed by a final answer"
    );
}

/// Every byte taken started the limit again, so a caller that read a little now and then held
/// the loop for as long as it liked.
#[test]
fn a_caller_that_takes_a_line_too_slowly_is_given_up() {
    let (mut caller, accepted) = UnixStream::pair().expect("connection");
    // Read to its end at this pace, the line takes well over half a minute.
    let answer = Answer::Chunk {
        channel: soma::OutputChannel::Stdout.into(),
        bytes: vec![b'x'; 2 << 20],
    };
    thread::spawn(move || {
        let mut some = [0_u8; 4096];
        while caller.read(&mut some).is_ok_and(|read| read > 0) {
            thread::sleep(Duration::from_millis(20));
        }
    });
    assert_eq!(channel::answer(&accepted, &answer), Err(()));
}

/// Each line started the limit again, so a caller that took every line just in time held the loop,
/// and a command long finished, for as many limits as there were lines. It is given up over all of
/// them, and the machine it asked is as good as before.
#[test]
fn a_streaming_caller_that_takes_every_line_just_in_time_does_not_hold_the_loop() {
    let (supervisor, far) = ControlSocket::pair().expect("pair");
    let executed = |stdout: usize| {
        let (operation, instance) = ("01".repeat(16), "02".repeat(16));
        format!(
            "executed operation={operation} instance={instance} status=code:0 stdout={stdout} stderr=0"
        )
    };
    let worker = thread::spawn(move || {
        let worker = ControlSocket::adopt(far);
        let ask = || worker.receive(MAX_REQUEST_BYTES, Duration::from_secs(30));
        ask().expect("the streamed command");
        // Lines that together are several times what the caller's connection holds.
        let chunk = Reply::Chunk(OutputStream::Stdout, &[b'x'; 4096]).encode();
        for _ in 0..64 {
            worker.send(&chunk).expect("a chunk");
        }
        worker.send(&executed(64 * 4096)).expect("its end");
        ask().expect("the next command");
        worker.send(&executed(0)).expect("its end");
    });
    let instance = InstanceId::new("0123456789abcdef0123456789abcdef").expect("instance");
    let mut backend = KvmBackend::owned_as(Role::MachineHost, None, Some(OsStr::new("off")))
        .expect("a backend that registers nothing");
    let held = Held::Jailed(Box::new(Jailed::for_test(supervisor)));
    backend.live = Some(Live::for_test(&instance, held));
    let (caller, mut accepted) = UnixStream::pair().expect("connection");
    let slow = thread::spawn(move || {
        let mut lines = std::io::BufReader::new(caller);
        let mut last = None;
        while let Some(answer) = channel::read_line::<Answer>(&mut lines) {
            last = Some(answer);
            // Well inside the limit for one line.
            thread::sleep(Duration::from_millis(50));
        }
        last
    });

    let call = Call::ExecuteStreaming {
        instance_id: instance.clone(),
        program: b"/bin/yes".to_vec(),
        arguments: Vec::new(),
        timeout_ms: 60_000,
        max_output_bytes: 4 << 20,
        context: crate::backend::kvm::evidence::WireContext::default(),
    };
    stream(&mut backend, &mut accepted, call);
    drop(accepted);

    assert!(
        matches!(slow.join().expect("caller"), Some(Answer::Chunk { .. })),
        "the caller is given up before the end of the stream"
    );
    let next = Call::Execute {
        instance_id: instance,
        program: b"/bin/true".to_vec(),
        arguments: Vec::new(),
        timeout_ms: 1_000,
        max_output_bytes: 64,
    };
    assert!(matches!(
        perform(&mut backend, next),
        Answer::Executed { .. }
    ));
    worker.join().expect("worker");
}
