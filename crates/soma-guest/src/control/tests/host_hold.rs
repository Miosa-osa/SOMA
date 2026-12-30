//! Holding the workload: a slow guest costs the capture its hold, and never the session.

use std::{thread, time::Duration};

use crate::{
    ControlFailureClass, ControlStage, FileOutcome, FileRequest, FlushOutcome, GuestApi,
    GuestMessage, HoldOutcome, HoldRequest, HostMessage, OwedAnswer, ProgramHold,
};

use super::host_file::repaired_host;

const HELD: HoldOutcome = HoldOutcome::Hold {
    programs: ProgramHold::Held,
    flush: FlushOutcome::NotRequested,
};

#[test]
fn a_late_answer_is_read_later_and_the_session_goes_on() {
    let (host, mut raw, observed) = repaired_host();
    let guest = thread::spawn(move || {
        let HostMessage::File { operation, request } = raw.receive() else {
            panic!("the level is asked first");
        };
        let FileRequest::Read { path, .. } = request else {
            panic!("a probe is a read");
        };
        let nonce = path.strip_prefix(crate::GUEST_API_PROBE_PREFIX).unwrap();
        let bytes = [b"7 ".as_slice(), nonce, b"\n"].concat();
        let bytes = bytes.into();
        let level = FileOutcome::Read { bytes, end: true };
        raw.send(GuestMessage::file_outcome(operation, level));
        for outcome in [HELD, HoldOutcome::Released { held_millis: 250 }] {
            let HostMessage::Hold { operation, .. } = raw.receive() else {
                panic!("a hold and its release");
            };
            // Longer than the host's patience below, for the hold.
            thread::sleep(Duration::from_millis(250));
            raw.send(GuestMessage::HoldOutcome { operation, outcome });
        }
        raw
    });

    let whole = Duration::from_secs(20);
    let (host, owed) = host.ask_guest_api(b"feedbeef").expect("asks");
    let (host, begun) = host.answers_within(whole).expect("answers");
    assert!(begun);
    let (host, answer) = host.owed_answer(owed, whole).expect("level");
    assert_eq!(answer, OwedAnswer::Api(GuestApi::Level(7)));

    let hold = HoldRequest::Hold { flush_millis: None };
    let (host, owed) = host.ask_hold(hold).expect("asks");
    let (host, begun) = host
        .answers_within(Duration::from_millis(20))
        .expect("a silent guest is no failure");
    assert!(!begun);
    let (host, answer) = host.owed_answer(owed, whole).expect("late");
    assert_eq!(answer, OwedAnswer::Hold(HELD));

    let (host, owed) = host.ask_hold(HoldRequest::Release).expect("asks");
    let (_host, answer) = host.owed_answer(owed, whole).expect("released");
    assert_eq!(
        answer,
        OwedAnswer::Hold(HoldOutcome::Released { held_millis: 250 })
    );
    assert_eq!(observed.poison(), 0);
    drop(guest.join().expect("guest"));
}

#[test]
fn a_guest_that_may_not_know_the_request_is_never_sent_one() {
    let (host, _raw, observed) = repaired_host();
    let Err(error) = host.ask_hold(HoldRequest::Release) else {
        panic!("the level was never learned");
    };
    assert_eq!(error.stage(), ControlStage::Hold);
    assert_eq!(error.class(), ControlFailureClass::Lifecycle);
    assert_eq!(observed.poison(), 1);
    assert!(!GuestApi::Legacy.has_program_hold());
    assert!(!GuestApi::Level(6).has_program_hold());
    assert!(GuestApi::Level(crate::GUEST_API_LEVEL).has_program_hold());
}
