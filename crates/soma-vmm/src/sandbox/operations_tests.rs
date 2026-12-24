//! A streaming command reports each output chunk before it ends, and an uncertain stream ends
//! the session the way an uncertain buffered command does.

use std::sync::mpsc::channel;
use std::thread::JoinHandle;
use std::time::Duration;

use soma_guest::{GuestCommand, OutputSource, TerminalStatus};

use super::session::{Completed, Request, Response};
use super::{Session, SessionError, SuspendTarget, Suspension};

mod refusals;

fn command() -> GuestCommand {
    GuestCommand::new(b"/bin/true".to_vec(), Vec::new(), 1_000, 1 << 20).expect("command")
}

fn completed() -> Completed {
    Completed {
        status: TerminalStatus::Exited(0),
        stdout: b"ab".to_vec(),
        stderr: Vec::new(),
    }
}

/// A session whose machine thread plays `script` once it receives a streaming command.
fn session_playing(
    script: impl FnOnce(&std::sync::mpsc::Sender<Response>) + Send + 'static,
) -> (Session, JoinHandle<Vec<&'static str>>) {
    let (request_tx, request_rx) = channel::<Request>();
    let (response_tx, response_rx) = channel();
    let stand_in = std::thread::spawn(move || {
        let mut seen = Vec::new();
        let mut script = Some(script);
        while let Ok(request) = request_rx.recv() {
            match request {
                Request::ExecuteStreaming(_) => {
                    seen.push("execute_streaming");
                    if let Some(script) = script.take() {
                        script(&response_tx);
                    }
                }
                _ => seen.push("other"),
            }
        }
        seen
    });
    let session = Session {
        requests: request_tx,
        responses: response_rx,
        thread: None,
        poisoned: false,
        pending: None,
        head_reads: Vec::new(),
    };
    (session, stand_in)
}

#[test]
fn chunks_arrive_in_order_before_the_completed_command() {
    let (mut session, stand_in) = session_playing(|responses| {
        responses
            .send(Response::Output(OutputSource::Stdout, b"a".to_vec()))
            .expect("send");
        responses
            .send(Response::Output(OutputSource::Stderr, b"w".to_vec()))
            .expect("send");
        responses
            .send(Response::Output(OutputSource::Stdout, b"b".to_vec()))
            .expect("send");
        responses
            .send(Response::Executed(Box::new(completed())))
            .expect("send");
    });
    let mut seen = Vec::new();
    let result = session
        .execute_streaming(command(), |source, bytes| {
            seen.push((source, bytes.to_vec()));
        })
        .expect("completes");
    assert_eq!(result.status, TerminalStatus::Exited(0));
    assert_eq!(
        seen,
        vec![
            (OutputSource::Stdout, b"a".to_vec()),
            (OutputSource::Stderr, b"w".to_vec()),
            (OutputSource::Stdout, b"b".to_vec()),
        ]
    );
    assert!(session.is_usable());
    drop(session);
    assert_eq!(
        stand_in.join().expect("stand-in"),
        vec!["execute_streaming"]
    );
}

#[test]
fn a_command_that_never_ends_is_bounded_by_the_whole_deadline_not_the_gap_between_chunks() {
    let (mut session, stand_in) = session_playing(|responses| {
        // A chunk every few milliseconds, forever, so no single gap ever exceeds the deadline.
        for _ in 0..200 {
            if responses
                .send(Response::Output(OutputSource::Stdout, b"x".to_vec()))
                .is_err()
            {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    });
    let mut chunks = 0_u32;
    let result = session.stream_within(command(), Duration::from_millis(100), |_, _| {
        chunks += 1;
    });
    assert_eq!(result.err(), Some(SessionError::Gone));
    assert!(
        chunks > 0 && chunks < 100,
        "{chunks} chunks before the deadline"
    );
    assert!(!session.is_usable(), "an uncertain stream ends the session");
    drop(session);
    let _ = stand_in.join();
}

#[test]
fn an_unexpected_reply_poisons_the_session() {
    let (mut session, stand_in) = session_playing(|responses| {
        responses
            .send(Response::Ready {
                head_reads: Vec::new(),
            })
            .expect("send");
    });
    let result = session.execute_streaming(command(), |_, _| {});
    assert_eq!(result.err(), Some(SessionError::Execute));
    assert!(!session.is_usable());
    drop(session);
    let _ = stand_in.join();
}

#[test]
fn a_failure_the_machine_reports_poisons_the_session_with_that_reason() {
    let (mut session, stand_in) = session_playing(|responses| {
        responses
            .send(Response::Failed(SessionError::Gone))
            .expect("send");
    });
    let result = session.execute_streaming(command(), |_, _| {});
    assert_eq!(result.err(), Some(SessionError::Gone));
    assert!(!session.is_usable());
    drop(session);
    let _ = stand_in.join();
}

#[test]
fn a_poisoned_session_refuses_a_streaming_command_without_sending_it() {
    let (mut session, stand_in) = session_playing(|_| {});
    session.poisoned = true;
    let result = session.execute_streaming(command(), |_, _| {});
    assert_eq!(result.err(), Some(SessionError::Poisoned));
    drop(session);
    assert!(stand_in.join().expect("stand-in").is_empty());
}

#[test]
fn a_command_the_guest_cannot_decode_is_refused_and_the_session_runs_the_next_one() {
    // The worker answers `ExecuteRefused` for a command it never sent; the session stays usable.
    let (request_tx, request_rx) = channel::<Request>();
    let (response_tx, response_rx) = channel();
    let stand_in = std::thread::spawn(move || {
        let mut answers = vec![
            Response::Executed(Box::new(completed())),
            Response::ExecuteRefused,
        ];
        while let Ok(request) = request_rx.recv() {
            if matches!(request, Request::Execute(_)) {
                let answer = answers.pop().expect("one answer per command");
                response_tx.send(answer).expect("send");
            }
        }
    });
    let mut session = Session {
        requests: request_tx,
        responses: response_rx,
        thread: None,
        poisoned: false,
        pending: None,
        head_reads: Vec::new(),
    };

    let refused = session.execute(command());
    assert_eq!(refused.err(), Some(SessionError::GuestAgentOutdated));
    assert!(
        session.is_usable(),
        "a refusal before sending keeps the session"
    );
    let ran = session.execute(command()).expect("the next command runs");
    assert_eq!(ran.status, TerminalStatus::Exited(0));
    drop(session);
    stand_in.join().expect("stand-in");
}

#[test]
fn a_paused_session_refuses_guest_operations_and_remains_usable_for_lifecycle_requests() {
    let (requests, received_requests) = channel();
    let (replies, responses) = channel();
    let worker = std::thread::spawn(move || {
        assert!(matches!(received_requests.recv(), Ok(Request::Pause)));
        replies.send(Response::Paused).unwrap();
        assert!(matches!(received_requests.recv(), Ok(Request::Execute(_))));
        replies.send(Response::GuestPaused).unwrap();
        assert!(matches!(received_requests.recv(), Ok(Request::Suspend(_))));
        replies.send(Response::GuestPaused).unwrap();
        assert!(matches!(received_requests.recv(), Ok(Request::Pause)));
        replies.send(Response::Paused).unwrap();
        assert!(matches!(received_requests.recv(), Ok(Request::Resume)));
        replies.send(Response::Resumed).unwrap();
        assert!(matches!(received_requests.recv(), Ok(Request::Resume)));
        replies.send(Response::Resumed).unwrap();
        assert!(matches!(received_requests.recv(), Ok(Request::Abort)));
        replies.send(Response::Halted).unwrap();
    });
    let mut session = Session {
        requests,
        responses,
        thread: Some(worker),
        poisoned: false,
        pending: None,
        head_reads: Vec::new(),
    };

    session.pause().expect("worker confirmed the pause");
    assert_eq!(
        session.execute(command()).err(),
        Some(SessionError::GuestPaused)
    );
    assert!(session.is_usable());
    // A suspension that failed instead would have the engine destroy the paused sandbox.
    let target = SuspendTarget {
        directory: std::path::PathBuf::new(),
    };
    assert!(matches!(session.suspend(target), Ok(Suspension::Refused)));
    assert!(session.is_usable());
    session.pause().expect("replay the completed pause");
    session.resume().expect("resume the original machine");
    session.resume().expect("retry resume");
    session.abort().expect("destroy the resumed machine").wait();
}

#[test]
fn everyone_who_waits_for_a_recursive_remove_outwaits_the_guest() {
    use super::ceiling;
    use crate::control::{FILE_CONTROL_CEILING, file_work};

    let work = |recursive| {
        file_work(&soma::FileOperation::Remove {
            path: b"/build".to_vec(),
            recursive,
        })
    };
    // The worker's own request to the guest may be in front of this one.
    let inside = soma_guest::RECURSIVE_REMOVE_BUDGET + ceiling::OWN_REQUEST;
    assert!(ceiling::FILE + work(true) > inside);
    assert!(FILE_CONTROL_CEILING + work(true) > ceiling::FILE + work(true));
    assert_eq!(work(false), Duration::ZERO);
}

/// A memory read behind the worker's own request gave a healthy sandbox up after five seconds.
#[test]
fn every_wait_for_a_ready_session_outlasts_the_workers_own_request() {
    use super::{BOOT_DEADLINE, EXIT_GRACE, ceiling, command_ceiling};

    // A guest that is only slow has minutes, and a vCPU as long to leave as under a checkpoint.
    assert!(ceiling::OWN_EXCHANGE >= Duration::from_mins(1));
    assert!(ceiling::OWN_PAUSE_GRACE >= Duration::from_secs(15));
    let own = ceiling::OWN_EXCHANGE + ceiling::OWN_PAUSE_GRACE;
    let command_time = Duration::from_millis(u64::from(command().timeout_millis()));
    for (wait, work) in [
        (ceiling::MEMORY, Duration::from_secs(5)),
        (ceiling::PAUSE, BOOT_DEADLINE),
        (ceiling::FILE, Duration::from_secs(120)),
        (
            ceiling::PTY,
            Duration::from_millis(u64::from(soma::MAX_PTY_WAIT_MILLIS)),
        ),
        (ceiling::WORKSPACE, Duration::from_secs(90)),
        (ceiling::SUSPEND, Duration::from_mins(11)),
        (ceiling::STOP, BOOT_DEADLINE + EXIT_GRACE),
        (ceiling::ABORT, EXIT_GRACE),
        (command_ceiling(&command()), command_time),
    ] {
        assert!(wait > own + work, "{wait:?} for {work:?}");
    }
}
