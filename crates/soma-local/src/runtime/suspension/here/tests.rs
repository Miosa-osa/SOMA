//! What an interrupted resume is settled as, from its mark and its Instance's record.

use soma::{InstanceId, LaunchSettlement, OperationId};

use super::{Launched, settled};
use crate::suspension::Mark;

mod flow;

fn mark() -> Mark {
    Mark {
        operation_id: OperationId::new("a".repeat(32)).expect("operation"),
        instance_id: InstanceId::new("a".repeat(32)).expect("instance"),
        ran: false,
        unsure: false,
    }
}

/// A resume launch whose publishing write failed leaves its record launching over a machine that
/// ran. The Instance is then destroyed and its record released. At no step of that does the
/// record, or its absence, say the Suspension may be resumed as another Instance.
#[test]
fn a_launch_left_launching_then_destroyed_then_released_never_reads_as_a_whole_suspension() {
    let left_launching = Some(LaunchSettlement::Unsettled);
    let destroyed = Some(LaunchSettlement::Unsettled);
    let released = Some(LaunchSettlement::NoRecord);
    let unreadable = None;
    for record in [left_launching, destroyed, released, unreadable] {
        assert!(
            matches!(settled(&mark(), record), Launched::Unsettled),
            "{record:?} must keep the Suspension and answer other resumes as busy"
        );
    }
}

#[test]
fn only_the_launchs_own_recorded_failure_says_the_suspension_is_whole() {
    assert!(matches!(
        settled(&mark(), Some(LaunchSettlement::NeverRan)),
        Launched::No
    ));
    assert!(matches!(
        settled(&mark(), Some(LaunchSettlement::Ran)),
        Launched::Yes
    ));
    let ran = Mark {
        ran: true,
        ..mark()
    };
    assert!(matches!(settled(&ran, None), Launched::Yes));
}

/// The same resume sent again after its record was released is admitted as a new launch, and if
/// that fails its record says "never ran" of the repeat. The attempt before it may have run.
#[test]
fn a_repeat_that_failed_over_an_unsettled_attempt_does_not_settle_the_attempt_before_it() {
    let unsure = Mark {
        unsure: true,
        ..mark()
    };
    assert!(matches!(
        settled(&unsure, Some(LaunchSettlement::NeverRan)),
        Launched::Unsettled
    ));
    assert!(matches!(
        settled(&unsure, Some(LaunchSettlement::Ran)),
        Launched::Yes
    ));
}
