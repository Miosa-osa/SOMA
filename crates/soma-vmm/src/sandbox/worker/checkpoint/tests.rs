//! A capture around a guest that holds its workload, one that never heard of that, and one that
//! is too slow to say.

use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use soma::{CheckpointFlush, CheckpointGuest, CheckpointPrograms};
use soma_guest::{
    FileFailure, FileOutcome, FileRequest, FlushOutcome, GuestApi, GuestControl, GuestRequest,
    HoldOutcome, HoldRequest, OperationId, ProgramHold,
};

use super::super::suspend::tests::{MemoryIo, served_by};
use super::{CheckpointJobError, Unsettled, around};

/// The answer of a guest that can hold its workload.
const HOLDS: Option<&[u8]> = Some(b"7");
const LONG: Duration = Duration::from_secs(30);

/// What happened to the guest and to the machine, in the order it happened.
type Journal = Arc<Mutex<Vec<String>>>;

fn note(journal: &Journal, line: &str) {
    journal.lock().expect("journal").push(line.to_owned());
}

/// A guest of `level` that serves holds until the shutdown; the answer to the first waits for
/// `late` when there is one.
fn holder(
    level: Option<&'static [u8]>,
    journal: Journal,
    late: Option<mpsc::Receiver<()>>,
) -> impl FnOnce(GuestControl<MemoryIo>) {
    move |mut guest| {
        let deadline = Instant::now() + LONG;
        let mut late = late;
        loop {
            let (next, request) = guest.next_request(deadline).expect("a request");
            let outcome = match request {
                GuestRequest::Hold { request, .. } => {
                    note(&journal, &format!("guest {request:?}"));
                    if let Some(late) = late.take() {
                        late.recv().expect("told to answer");
                    }
                    match request {
                        HoldRequest::Hold { .. } => HoldOutcome::Hold {
                            programs: ProgramHold::Held,
                            flush: FlushOutcome::Written,
                        },
                        // More than the whole exchange can have taken.
                        HoldRequest::Release => HoldOutcome::Released {
                            held_millis: u32::MAX,
                        },
                    }
                }
                GuestRequest::File { request, .. } => {
                    let FileRequest::Read { path, .. } = request else {
                        panic!("a probe is a read");
                    };
                    let nonce = path.rsplit(|byte| *byte == b'/').next().expect("nonce");
                    let answer =
                        level.map_or(FileOutcome::Failed(FileFailure::NotFound), |level| {
                            FileOutcome::Read {
                                bytes: [level, b" ", nonce, b"\n"].concat().into(),
                                end: true,
                            }
                        });
                    guest = next.file_outcome(&answer, deadline).expect("sent");
                    continue;
                }
                GuestRequest::Shutdown { .. } => {
                    next.shutdown_ack(deadline).expect("acknowledged");
                    return;
                }
                other => panic!("unexpected {other:?}"),
            };
            guest = next.hold_outcome(outcome, deadline).expect("sent");
        }
    }
}

fn shut_down(session: Unsettled<MemoryIo>) {
    let control = session.settle(&mut None).expect("the session goes on");
    let operation = OperationId::new([9; 16]).expect("operation");
    control.shutdown(operation).expect("still answers");
}

#[test]
fn the_workload_stands_still_for_the_capture_and_no_longer() {
    let journal = Journal::default();
    let (control, guest) = served_by(holder(HOLDS, Arc::clone(&journal), None));
    let machine = Arc::clone(&journal);
    let begun = Instant::now();

    let (session, captured, note_of_guest) =
        around(control, &mut None, Some(250), LONG, |resumed| {
            note(&machine, "captured");
            resumed();
            Ok(())
        })
        .expect("a session");

    captured.expect("captured");
    let CheckpointGuest {
        programs,
        stopped_ms,
        flush,
    } = note_of_guest;
    assert_eq!(programs, CheckpointPrograms::Frozen);
    assert_eq!(flush, CheckpointFlush::Written);
    let stopped = u128::from(stopped_ms.expect("a pause"));
    assert!(stopped <= begun.elapsed().as_millis(), "{stopped} ms");
    shut_down(session.expect("open"));
    guest.join().expect("guest");
    let expected = [
        "guest Hold { flush_millis: Some(250) }",
        "captured",
        "guest Release",
    ];
    assert_eq!(*journal.lock().expect("journal"), expected);
}

#[test]
fn an_older_guest_is_captured_as_before_and_the_note_says_so() {
    let journal = Journal::default();
    let (control, guest) = served_by(holder(None, Arc::clone(&journal), None));
    // It answers the question for its level as one that has none does.
    let mut api = None;

    let (session, captured, noted) = around(control, &mut api, Some(250), LONG, |resumed| {
        resumed();
        Ok(())
    })
    .expect("a session");

    captured.expect("captured");
    assert_eq!(api, Some(GuestApi::Legacy));
    assert_eq!(noted.programs, CheckpointPrograms::Unsupported);
    assert_eq!(noted.stopped_ms, None);
    assert_eq!(noted.flush, CheckpointFlush::Unsupported);
    shut_down(session.expect("open"));
    guest.join().expect("guest");
    assert!(
        journal.lock().expect("journal").is_empty(),
        "never sent one"
    );
}

#[test]
fn a_guest_that_does_not_answer_holds_up_neither_the_capture_nor_its_own_session() {
    let journal = Journal::default();
    let (answer, late) = mpsc::channel();
    let (control, guest) = served_by(holder(HOLDS, Arc::clone(&journal), Some(late)));
    let begun = Instant::now();
    let patience = Duration::from_millis(500);

    let (session, captured, noted) = around(control, &mut None, None, patience, |resumed| {
        resumed();
        Ok(())
    })
    .expect("a session");

    captured.expect("captured");
    assert!(begun.elapsed() < LONG);
    assert_eq!(noted.programs, CheckpointPrograms::NoAnswer);
    assert_eq!(noted.flush, CheckpointFlush::NotRequested);
    // It answers in the end, and is let go for the hold it may have made meanwhile.
    answer.send(()).expect("told");
    shut_down(session.expect("open"));
    guest.join().expect("guest");
    let expected = ["guest Hold { flush_millis: None }", "guest Release"];
    assert_eq!(*journal.lock().expect("journal"), expected);
}

#[test]
fn a_refused_capture_lets_the_workload_go() {
    let journal = Journal::default();
    let (control, guest) = served_by(holder(HOLDS, Arc::clone(&journal), None));

    let (session, captured, _) = around(control, &mut None, None, LONG, |_| {
        Err::<(), _>(CheckpointJobError::CaptureRefused)
    })
    .expect("a session");

    assert_eq!(captured, Err(CheckpointJobError::CaptureRefused));
    shut_down(session.expect("open"));
    guest.join().expect("guest");
    let last = journal.lock().expect("journal").last().cloned();
    assert_eq!(last.as_deref(), Some("guest Release"));
}
