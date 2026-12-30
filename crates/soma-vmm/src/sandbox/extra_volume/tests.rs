use std::sync::mpsc::channel;

use super::*;

fn test_session(
    handler: impl FnOnce(std::sync::mpsc::Receiver<Request>, std::sync::mpsc::Sender<Response>)
    + Send
    + 'static,
) -> (Session, std::thread::JoinHandle<()>) {
    let (request_tx, request_rx) = channel::<Request>();
    let (response_tx, response_rx) = channel::<Response>();
    let worker = std::thread::spawn(move || handler(request_rx, response_tx));
    let session = Session {
        requests: request_tx,
        responses: response_rx,
        thread: None,
        poisoned: false,
        pending: None,
        head_reads: Vec::new(),
    };
    (session, worker)
}

#[test]
fn initial_attach_rolls_back_previously_attached_slots_on_refusal() {
    let (mut session, worker) = test_session(|requests, responses| {
        let mut log = Vec::new();
        while let Ok(Request::ExtraVolume(change)) = requests.recv() {
            match change {
                ExtraVolumeChange::Attach {
                    slot: 0,
                    read_only: false,
                    ..
                } => {
                    log.push("attach 0");
                    responses
                        .send(Response::ExtraVolume(ExtraVolumeStatus::Done))
                        .expect("send");
                }
                ExtraVolumeChange::Attach {
                    slot: 1,
                    read_only: true,
                    ..
                } => {
                    log.push("attach 1");
                    responses
                        .send(Response::ExtraVolume(ExtraVolumeStatus::InvalidFilesystem))
                        .expect("send");
                }
                ExtraVolumeChange::Detach { slot: 0 } => {
                    log.push("detach 0");
                    responses
                        .send(Response::ExtraVolume(ExtraVolumeStatus::Done))
                        .expect("send");
                }
                _ => panic!("unexpected change"),
            }
        }
        assert_eq!(log, vec!["attach 0", "attach 1", "detach 0"]);
    });

    let error = session
        .attach_initial_extra_volumes(vec![
            InitialExtraVolume {
                slot: 0,
                file: tempfile::tempfile().expect("f0"),
                read_only: false,
            },
            InitialExtraVolume {
                slot: 1,
                file: tempfile::tempfile().expect("f1"),
                read_only: true,
            },
        ])
        .expect_err("slot 1 refused");
    assert_eq!(
        error,
        InitialExtraVolumeError::Refused {
            slot: 1,
            status: ExtraVolumeStatus::InvalidFilesystem,
        }
    );
    assert!(session.is_usable());
    drop(session);
    worker.join().expect("worker");
}

#[test]
fn duplicate_or_out_of_range_initial_slots_fail_before_sending_anything() {
    let (mut session, worker) = test_session(|requests, _responses| {
        assert!(requests.recv().is_err(), "no request may be sent");
    });
    assert_eq!(
        session.attach_initial_extra_volumes(vec![InitialExtraVolume {
            slot: 4,
            file: tempfile::tempfile().expect("f"),
            read_only: false,
        }]),
        Err(InitialExtraVolumeError::InvalidSlot(4))
    );
    assert_eq!(
        session.attach_initial_extra_volumes(vec![
            InitialExtraVolume {
                slot: 2,
                file: tempfile::tempfile().expect("f1"),
                read_only: false,
            },
            InitialExtraVolume {
                slot: 2,
                file: tempfile::tempfile().expect("f2"),
                read_only: true,
            },
        ]),
        Err(InitialExtraVolumeError::DuplicateSlot(2))
    );
    drop(session);
    worker.join().expect("worker");
}

#[test]
fn paused_session_refuses_extra_volume_without_poisoning() {
    let (mut session, worker) = test_session(|requests, responses| {
        while let Ok(Request::ExtraVolume(_)) = requests.recv() {
            responses.send(Response::GuestPaused).expect("send");
        }
    });
    let err = session
        .detach_extra_volume(0)
        .expect_err("paused guest refuses extra volume");
    assert_eq!(err, SessionError::GuestPaused);
    assert!(session.is_usable());
    drop(session);
    worker.join().expect("worker");
}
