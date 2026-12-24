//! That a caller is told of a full disk only when it knows that its machine runs on.

use soma::BackendFailureKind;

use super::{super::super::wire::Refusal, Answer, Call, suspended};

const FULL: Result<bool, BackendFailureKind> = Err(BackendFailureKind::CapacityExhausted);

/// A caller built before the room check ends the machine on a refusal it does not know.
#[test]
fn a_caller_that_does_not_say_it_knows_is_answered_as_before_the_room_was_checked() {
    let told = |call: &str| {
        let call = serde_json::from_str(call).expect("a call");
        let Call::Suspend { knows_no_room, .. } = call else {
            panic!("a suspension");
        };
        suspended(FULL, knows_no_room)
    };
    let sent = |field: &str| {
        let instance = "0123456789abcdef0123456789abcdef";
        told(&format!(
            r#"{{"suspend":{{"instance_id":"{instance}","staging":"/staging"{field}}}}}"#
        ))
    };

    assert!(matches!(sent(""), Answer::SuspendRefused));
    assert!(matches!(
        sent(r#","knows_no_room":false"#),
        Answer::SuspendRefused
    ));
    assert!(matches!(
        sent(r#","knows_no_room":true"#),
        Answer::Refused(Refusal::CapacityExhausted)
    ));
    // Any other failure is the same for both.
    assert!(matches!(
        suspended(Err(BackendFailureKind::GuestFailure), false),
        Answer::Refused(Refusal::GuestFailure)
    ));
}
