//! The supervisor's side of a streaming command against a worker that is only a socket.

use std::{os::fd::OwnedFd, thread};

use soma::{BackendFailureKind, OutputChannel};
use soma_guest::GuestCommand;
use soma_jail::ControlSocket;
use soma_vmm::control::{Reply, Request};
use soma_vmm::{OperationId, control::OutputStream};

use super::Jailed;

fn command() -> GuestCommand {
    GuestCommand::new(b"/bin/true".to_vec(), Vec::new(), 1_000, 64).expect("command")
}

/// A worker end that reads one request and then sends `replies`, one packet each.
fn worker(end: OwnedFd, replies: Vec<String>) -> thread::JoinHandle<String> {
    thread::spawn(move || {
        let socket = ControlSocket::adopt(end);
        let request = socket
            .receive(
                soma_vmm::control::MAX_REQUEST_BYTES,
                std::time::Duration::from_secs(5),
            )
            .expect("a request");
        for reply in replies {
            socket.send(&reply).expect("send");
        }
        request
    })
}

fn executed(stdout: u64, stderr: u64) -> String {
    // The operation and instance are not compared by the supervisor's streaming reader, which
    // reads status and counts; they only have to parse.
    format!(
        "executed operation={} instance={} status=code:0 stdout={stdout} stderr={stderr}",
        "01".repeat(16),
        "02".repeat(16)
    )
}

fn chunk(stream: OutputStream, bytes: &[u8]) -> String {
    Reply::Chunk(stream, bytes).encode()
}

#[test]
fn chunks_reach_the_sink_and_the_totals_match_the_final_reply() {
    let (supervisor, far) = ControlSocket::pair().expect("pair");
    let mut jailed = Jailed::for_test(supervisor);
    let worker = worker(
        far,
        vec![
            chunk(OutputStream::Stdout, b"ab"),
            chunk(OutputStream::Stderr, b"w"),
            chunk(OutputStream::Stdout, b"c"),
            executed(3, 1),
        ],
    );
    let mut seen = Vec::new();
    let completed = jailed
        .execute_streaming(&command(), &mut |channel, bytes| {
            seen.push((channel, bytes.to_vec()));
        })
        .expect("completes");
    assert_eq!(completed.stdout, b"abc");
    assert_eq!(completed.stderr, b"w");
    assert_eq!(
        seen,
        vec![
            (OutputChannel::Stdout, b"ab".to_vec()),
            (OutputChannel::Stderr, b"w".to_vec()),
            (OutputChannel::Stdout, b"c".to_vec()),
        ]
    );
    let request = worker.join().expect("worker");
    assert!(request.starts_with("execute_stream "));
    assert!(!jailed.poisoned);
}

/// The clock ran on while the reader took its time, and the answer that had been waiting all
/// along was then never read: the handle was poisoned and the machine lost.
#[test]
fn a_reader_that_stalls_past_the_deadline_still_gets_the_answer() {
    let (supervisor, far) = ControlSocket::pair().expect("pair");
    let mut jailed = Jailed::for_test(supervisor);
    let worker = worker(
        far,
        vec![
            chunk(OutputStream::Stdout, b"ab"),
            chunk(OutputStream::Stdout, b"c"),
            executed(3, 0),
        ],
    );
    let within = std::time::Duration::from_secs(2);
    let mut chunks = 0;
    let completed = jailed.stream_within(
        &command(),
        &mut |_, _| {
            chunks += 1;
            if chunks == 1 {
                thread::sleep(within);
            }
        },
        within,
    );
    assert_eq!(completed.expect("completes").stdout, b"abc");
    assert!(!jailed.poisoned);
    let _ = worker.join();
}

#[test]
fn counts_that_disagree_with_the_chunks_poison_the_handle() {
    let (supervisor, far) = ControlSocket::pair().expect("pair");
    let mut jailed = Jailed::for_test(supervisor);
    let _worker = worker(
        far,
        vec![chunk(OutputStream::Stdout, b"ab"), executed(3, 0)],
    );
    let failure = jailed.execute_streaming(&command(), &mut |_, _| {}).err();
    assert_eq!(failure, Some(BackendFailureKind::GuestFailure));
    assert!(jailed.poisoned);
}

#[test]
fn output_past_the_allowance_poisons_the_handle_and_is_not_delivered() {
    let (supervisor, far) = ControlSocket::pair().expect("pair");
    let mut jailed = Jailed::for_test(supervisor);
    let command = GuestCommand::new(b"/bin/true".to_vec(), Vec::new(), 1_000, 4).expect("command");
    let _worker = worker(
        far,
        vec![
            chunk(OutputStream::Stdout, b"abc"),
            chunk(OutputStream::Stdout, b"de"),
        ],
    );
    let mut delivered = 0;
    let failure = jailed
        .execute_streaming(&command, &mut |_, bytes| delivered += bytes.len())
        .err();
    assert_eq!(failure, Some(BackendFailureKind::GuestFailure));
    assert_eq!(delivered, 3);
    assert!(jailed.poisoned);
}

/// The count sizes the buffer the output is read back into, and one this large aborts a release
/// build that allocates it.
#[test]
fn a_buffered_command_that_names_more_output_than_allowed_poisons_the_handle() {
    let (supervisor, far) = ControlSocket::pair().expect("pair");
    let mut jailed = Jailed::for_test(supervisor);
    let _worker = worker(far, vec![executed(u64::MAX, 0)]);
    let failure = jailed.execute(&command()).err();
    assert_eq!(failure, Some(BackendFailureKind::GuestFailure));
    assert!(jailed.poisoned);
}

#[test]
fn a_worker_that_predates_the_request_refuses_it_and_the_handle_stays_usable() {
    let (supervisor, far) = ControlSocket::pair().expect("pair");
    let mut jailed = Jailed::for_test(supervisor);
    let _worker = worker(far, vec!["rejected unknown request".to_owned()]);
    let failure = jailed
        .execute_streaming(&command(), &mut |_, _| panic!("no chunk"))
        .err();
    assert_eq!(failure, Some(BackendFailureKind::WorkloadRejected));
    assert!(
        !jailed.poisoned,
        "a stated refusal is not an uncertain exchange"
    );
}

#[test]
fn a_command_the_worker_refused_reads_as_the_refusal_and_keeps_the_handle() {
    for (named, read) in [
        ("CommandRefused", BackendFailureKind::WorkloadRejected),
        ("GuestAgentOutdated", BackendFailureKind::GuestAgentOutdated),
    ] {
        for streaming in [false, true] {
            let (supervisor, far) = ControlSocket::pair().expect("pair");
            let mut jailed = Jailed::for_test(supervisor);
            let _worker = worker(
                far,
                vec![format!(
                    "failure kind={named} phase=Execute recovery=DoNotRetry \
                     cleanup=NotRequired milestones=none"
                )],
            );
            let outcome = if streaming {
                jailed.execute_streaming(&command(), &mut |_, _| panic!("no chunk"))
            } else {
                jailed.execute(&command())
            };
            assert_eq!(outcome.err(), Some(read), "{named} {streaming}");
            assert!(!jailed.poisoned, "{named} {streaming}");
        }
    }
}

#[test]
fn a_worker_that_goes_silent_poisons_the_handle() {
    let (supervisor, far) = ControlSocket::pair().expect("pair");
    let mut jailed = Jailed::for_test(supervisor);
    // The worker reads the request and hangs up without answering.
    let worker = worker(far, Vec::new());
    let failure = jailed.execute_streaming(&command(), &mut |_, _| {}).err();
    let _ = worker.join();
    assert_eq!(failure, Some(BackendFailureKind::Unavailable));
    assert!(jailed.poisoned);
}

#[test]
fn a_poisoned_handle_refuses_without_addressing_the_worker() {
    let (supervisor, _far) = ControlSocket::pair().expect("pair");
    let mut jailed = Jailed::for_test(supervisor);
    jailed.poisoned = true;
    let failure = jailed.execute_streaming(&command(), &mut |_, _| {}).err();
    assert_eq!(failure, Some(BackendFailureKind::Unavailable));
}

#[test]
fn the_request_the_supervisor_sends_decodes_as_a_streaming_request() {
    let (supervisor, far) = ControlSocket::pair().expect("pair");
    let mut jailed = Jailed::for_test(supervisor);
    let worker = worker(far, vec![executed(0, 0)]);
    jailed
        .execute_streaming(&command(), &mut |_, _| {})
        .expect("completes");
    let packet = worker.join().expect("worker");
    assert!(matches!(
        Request::decode(&packet),
        Ok(Request::ExecuteStreaming(_))
    ));
    let _ = OperationId::new([1; 16]);
}

fn command_with_stdin(bytes: usize) -> GuestCommand {
    GuestCommand::new(b"/bin/cat".to_vec(), Vec::new(), 1_000, 64)
        .and_then(|command| {
            command.with_context(soma_guest::CommandContext {
                stdin: vec![b'x'; bytes],
                ..soma_guest::CommandContext::default()
            })
        })
        .expect("a command the guest protocol itself admits")
}

/// Standard input and arguments up to the full guest-protocol ceilings (`32 KiB`) travel hex
/// encoded inside one control packet now that `MAX_REQUEST_BYTES` is 144 KiB and `ControlSocket`
/// raises `SO_SNDBUF`/`SO_RCVBUF` to at least 256 KiB.
#[test]
fn large_stdin_up_to_guest_limit_is_sent_whole_over_control_socket() {
    for stdin in [8 * 1024, 16 * 1024, 32 * 1024] {
        for streaming in [false, true] {
            let (supervisor, far) = ControlSocket::pair().expect("pair");
            let mut jailed = Jailed::for_test(supervisor);
            let worker = worker(far, vec![executed(0, 0)]);
            let outcome = if streaming {
                jailed.execute_streaming(&command_with_stdin(stdin), &mut |_, _| {})
            } else {
                jailed.execute(&command_with_stdin(stdin))
            };
            assert_eq!(outcome.err(), None, "{stdin} {streaming}");
            assert!(!jailed.poisoned);
            let packet = worker.join().expect("worker");
            assert!(
                packet.len() > stdin * 2,
                "the whole {stdin}-byte stdin travelled hex encoded"
            );
            let decoded = Request::decode(&packet).expect("decodes whole packet");
            assert!(matches!(
                decoded,
                Request::Execute(_) | Request::ExecuteStreaming(_)
            ));
        }
    }
}

#[test]
fn stdin_that_fits_the_packet_is_sent_whole() {
    let (supervisor, far) = ControlSocket::pair().expect("pair");
    let mut jailed = Jailed::for_test(supervisor);
    let worker = worker(far, vec![executed(0, 0)]);
    let _ = jailed.execute_streaming(&command_with_stdin(7 * 1024), &mut |_, _| {});
    let request = worker.join().expect("worker");
    assert!(request.starts_with("execute_stream "), "{}", &request[..24]);
    assert!(
        request.len() > 14 * 1024,
        "the whole standard input travelled hex encoded"
    );
}
