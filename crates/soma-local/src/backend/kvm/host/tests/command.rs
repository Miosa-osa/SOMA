//! What a caller of a buffered command must be ready for: its longest run and its largest answer.

use std::{
    io::BufReader,
    os::unix::net::UnixListener,
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};

use soma::{BackendFailureKind, CommandStatus, ExecutionLimits};
use soma_guest::GuestCommand;
use soma_vmm::sandbox::command_ceiling;

use super::{ONE, channel, instance};
use crate::backend::kvm::{
    checkpoint::CHECKPOINT_CEILING,
    evidence::{CommandParts, WireContext},
    host::{
        self, HostFailure,
        command::answer_ceiling,
        transport::ask,
        wire::{Answer, Call, MAX_LINE_BYTES},
    },
    jailed::supervised_ceiling,
};

fn parts() -> CommandParts {
    CommandParts {
        program: b"/bin/true".to_vec(),
        arguments: Vec::new(),
        timeout_ms: 1_000,
        max_output_bytes: ExecutionLimits::MAX_OUTPUT_BYTES,
        context: WireContext::default(),
    }
}

/// The caller gave up after five and a half minutes whatever the command's timeout was, and the
/// sandbox of a command that was still running was released for it.
#[test]
fn every_wait_around_a_command_outlasts_the_one_inside_it() {
    for timeout_ms in [1, 299_000, 330_000, soma_guest::MAX_TIMEOUT_MILLIS] {
        let command = GuestCommand::new(b"/bin/true".to_vec(), Vec::new(), timeout_ms, 1)
            .expect("an admitted timeout");
        let guest = Duration::from_millis(u64::from(timeout_ms));
        let session = command_ceiling(&command);
        let supervisor = supervised_ceiling(&command);
        assert!(session > guest);
        assert!(supervisor > session);
        assert!(answer_ceiling(timeout_ms) > supervisor);
    }
    // A checkpoint takes no Instance turn, so the host may be serving one first.
    assert!(host::TURN_CEILING > CHECKPOINT_CEILING);
}

/// A recursive remove whose caller had died kept its host busy for up to an hour. The next
/// command gave up behind it, its machine was released for an outcome nobody observed, and the
/// host still ran the command and then the release once the remove had ended.
///
/// The wait is measured, because it lasted twice the turn while each write had its own.
#[test]
fn a_call_whose_turn_does_not_come_was_never_asked() {
    let directory = tempfile::tempdir().expect("directory");
    let id = instance(ONE);
    let listener = UnixListener::bind(channel::socket_path(directory.path(), &id)).expect("bind");
    let call = Call::Cleanup {
        instance_id: id.clone(),
        forced: true,
    };
    let (turn, within) = (Duration::from_secs(5), Duration::from_mins(1));

    // The host is busy: it holds its socket and accepts nobody.
    let started = Instant::now();
    let asked = ask(directory.path(), &id, &call, turn, within);
    let waited = started.elapsed();
    // Short of twice the turn, and otherwise as much as a loaded runner may need.
    assert!(waited >= turn && waited < turn * 9 / 5, "{waited:?}");
    assert!(matches!(
        asked,
        Err(HostFailure::Refused(BackendFailureKind::MachineBusy))
    ));

    let (stream, _) = listener.accept().expect("the caller that gave up");
    let heard = channel::hear::<Call>(&stream, Duration::from_secs(10), MAX_LINE_BYTES);
    assert!(heard.is_none(), "nothing is left for the host to serve");
}

/// The engine wrote that the Instance was being suspended before the host's turn had come, and a
/// restart during the wait ended a machine whose guest had been told nothing.
#[test]
fn a_suspension_begins_when_its_turn_has_come_and_is_not_sent_when_it_cannot() {
    let directory = tempfile::tempdir().expect("directory");
    let id = instance(ONE);
    let listener = UnixListener::bind(channel::socket_path(directory.path(), &id)).expect("bind");
    let listening = AtomicBool::new(false);
    let refused = thread::scope(|scope| {
        let host = scope.spawn(|| {
            thread::sleep(Duration::from_millis(300));
            listening.store(true, Ordering::SeqCst);
            let (stream, _) = listener.accept().expect("the caller");
            channel::hear::<Call>(&stream, Duration::from_secs(10), MAX_LINE_BYTES)
        });
        let refused = host::suspend(directory.path(), &id, "/staging".into(), &|| {
            assert!(listening.load(Ordering::SeqCst), "begun while it waited");
            Err(BackendFailureKind::MachineBusy)
        });
        assert!(host.join().expect("host").is_none(), "nothing was asked");
        refused
    });
    assert!(matches!(
        refused,
        Err(HostFailure::Refused(BackendFailureKind::MachineBusy))
    ));
}

/// The host waits thirty seconds for a call it has turned to, and the record of the suspension is
/// written in that time. A write that outlasted it was read as a suspension nobody saw the end of,
/// and the machine was released although its guest had been told nothing.
#[test]
fn a_suspension_whose_beginning_outlasts_the_host_was_never_asked() {
    let directory = tempfile::tempdir().expect("directory");
    let id = instance(ONE);
    let listener = UnixListener::bind(channel::socket_path(directory.path(), &id)).expect("bind");
    let (left, leaving) = std::sync::mpsc::channel();
    let refused = thread::scope(|scope| {
        scope.spawn(move || {
            let (stream, _) = listener.accept().expect("the caller");
            let heard = channel::hear::<Call>(&stream, Duration::from_secs(2), MAX_LINE_BYTES);
            assert!(heard.is_none(), "nothing was asked");
            drop(stream);
            left.send(()).expect("the caller waits");
        });
        host::suspend(directory.path(), &id, "/staging".into(), &|| {
            leaving.recv().expect("the host gave up");
            Ok(())
        })
    });
    assert!(matches!(
        refused,
        Err(HostFailure::Refused(BackendFailureKind::MachineBusy))
    ));
}

/// An old save waited behind a long command for a caller that had gone, and landed on a newer one.
#[test]
fn a_file_change_whose_caller_goes_away_before_its_turn_is_never_sent() {
    let directory = tempfile::tempdir().expect("directory");
    let id = instance(ONE);
    let listener = UnixListener::bind(channel::socket_path(directory.path(), &id)).expect("bind");
    let save = soma::FileOperation::Write {
        path: b"/workspace/a".to_vec(),
        bytes: b"old".to_vec(),
    };
    let started = Instant::now();
    let left = started + Duration::from_millis(300);
    let caller = soma::FileCaller::new(move || Instant::now() >= left);
    // The host is busy: it holds its socket and accepts nobody.
    let asked = host::file(directory.path(), &id, &save, Some(&caller));
    assert!(started.elapsed() < Duration::from_mins(1));
    assert!(matches!(
        asked,
        Err(HostFailure::Refused(BackendFailureKind::MachineBusy))
    ));
    let (stream, _) = listener.accept().expect("the call that was given up");
    let heard = channel::hear::<Call>(&stream, Duration::from_secs(10), MAX_LINE_BYTES);
    assert!(heard.is_none(), "nothing is left for the host to serve");
}

/// A command that was reported unanswered ran all the same once the one before it had ended, so a
/// caller that sent it again had it run twice.
#[test]
fn a_command_whose_caller_goes_away_before_its_turn_is_never_sent() {
    let directory = tempfile::tempdir().expect("directory");
    let id = instance(ONE);
    let listener = UnixListener::bind(channel::socket_path(directory.path(), &id)).expect("bind");
    for streamed in [false, true] {
        let left = Instant::now() + Duration::from_millis(300);
        let caller = soma::FileCaller::new(move || Instant::now() >= left);
        let caller = Some(&caller);
        // The host is busy: it holds its socket and accepts nobody.
        let asked = if streamed {
            host::execute_streaming(directory.path(), &id, parts(), caller, &mut |_, _| {})
        } else {
            host::execute(directory.path(), &id, parts(), caller)
        };
        assert!(matches!(
            asked,
            Err(HostFailure::Refused(BackendFailureKind::MachineBusy))
        ));
        let (stream, _) = listener.accept().expect("the command that was given up");
        let heard = channel::hear::<Call>(&stream, Duration::from_secs(10), MAX_LINE_BYTES);
        assert!(heard.is_none(), "nothing is left for the host to serve");
    }
}

/// What the host does first must not be taken from the time the answer has.
#[test]
fn the_wait_for_an_answer_starts_when_the_host_listens() {
    let directory = tempfile::tempdir().expect("directory");
    let id = instance(ONE);
    let listener = UnixListener::bind(channel::socket_path(directory.path(), &id)).expect("bind");
    let host = thread::spawn(move || {
        thread::sleep(Duration::from_secs(5));
        let (stream, _) = listener.accept().expect("a client");
        let heard = channel::hear::<Call>(&stream, Duration::from_secs(10), MAX_LINE_BYTES);
        assert!(matches!(heard, Some(Call::Pause { .. })));
        channel::answer(&stream, &Answer::Paused)
    });
    let call = Call::Pause {
        instance_id: id.clone(),
    };
    let (turn, within) = (Duration::from_mins(1), Duration::from_secs(4));
    let answer = ask(directory.path(), &id, &call, turn, within);
    assert!(matches!(answer, Ok(Answer::Paused)));
    host.join().expect("host").expect("written");
}

/// Every byte crosses as up to four characters, so an admitted output near the limit was a line
/// the caller refused to read, and its sandbox was released.
#[test]
fn the_largest_admitted_output_is_read_whole() {
    let size = usize::try_from(ExecutionLimits::MAX_OUTPUT_BYTES).expect("fits");
    let directory = tempfile::tempdir().expect("directory");
    let id = instance(ONE);
    let listener = UnixListener::bind(channel::socket_path(directory.path(), &id)).expect("bind");
    let host = thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("a client");
        let mut reader = BufReader::new(stream.try_clone().expect("clone"));
        channel::read_line::<Call>(&mut reader).expect("a call");
        let answer = Answer::Executed {
            status: CommandStatus::Exited { code: 0 },
            stdout: vec![0xff; size],
            stderr: Vec::new(),
        };
        channel::write_line(&mut stream, &answer)
    });
    let executed = host::execute(directory.path(), &id, parts(), None).expect("the answer is read");
    assert!(executed.stdout.len() == size && executed.stdout.iter().all(|byte| *byte == 0xff));
    host.join().expect("host").expect("written");
}
