//! Which ending of a command the session reads as a refusal that started nothing.

use std::sync::mpsc::channel;
use std::time::Duration;

use soma_guest::{OutputSource, TerminalStatus};

use super::super::session::{Completed, Response};
use super::super::{Session, SessionError};
use super::command;

/// What a session answers for a command whose guest reported `status` over `stdout`, and whether
/// the next command can still be sent.
fn answered(
    streaming: bool,
    status: TerminalStatus,
    stdout: &[u8],
) -> (Result<TerminalStatus, SessionError>, bool) {
    let (requests, received) = channel();
    let (replies, responses) = channel();
    // A stream hands its output over as it arrives, and the ending need not repeat it.
    let (chunk, kept) = if streaming {
        (stdout, &b""[..])
    } else {
        (&b""[..], stdout)
    };
    if !chunk.is_empty() {
        replies
            .send(Response::Output(OutputSource::Stdout, chunk.to_vec()))
            .expect("send");
    }
    replies
        .send(Response::Executed(Box::new(Completed {
            status,
            stdout: kept.to_vec(),
            stderr: Vec::new(),
        })))
        .expect("send");
    let mut session = Session {
        requests,
        responses,
        thread: None,
        poisoned: false,
        pending: None,
        head_reads: Vec::new(),
    };
    let within = Duration::from_secs(5);
    let answer = if streaming {
        session.execute_streaming(command(), within, |_, _| {})
    } else {
        session.execute(command(), within)
    };
    drop(received);
    (answer.map(|ran| ran.status), session.is_usable())
}

#[test]
fn only_an_invocation_the_agent_refused_outright_is_a_refused_command() {
    let refusal = TerminalStatus::AgentFailed(TerminalStatus::AGENT_REFUSED_INVOCATION);
    // The process group the agent could not identify: something ran, and nobody can say what.
    let broken = TerminalStatus::AgentFailed(3);
    for streaming in [false, true] {
        assert_eq!(
            answered(streaming, refusal, b""),
            (Err(SessionError::CommandRefused), true)
        );
        assert_eq!(answered(streaming, refusal, b"ran").0, Ok(refusal));
        assert_eq!(answered(streaming, broken, b"").0, Ok(broken));
    }
}
