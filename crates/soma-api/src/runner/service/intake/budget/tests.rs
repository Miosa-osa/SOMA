//! What a body is charged, and what one tenant can take from the others.

use super::{Budget, MAX_BUFFERED_BODY_BYTES, MAX_TENANT_BODY_BYTES, Unkept};

/// A body is charged for what arrived, so one that sends more than it declared is charged
/// for all of it, and one that declared much and sent nothing is charged nothing.
#[test]
fn a_body_holds_exactly_the_room_of_the_bytes_kept() {
    let budget = Budget::new();
    let free = || budget.all.available_permits();
    let all = free();
    let mut room = budget.room(Some("t-1".to_owned()));
    let mut body = bytes::BytesMut::new();
    assert_eq!(free(), all, "nothing is held before a byte arrives");
    let piece = vec![7_u8; 64 * 1024];
    for _ in 0..4 {
        room.keep(&mut body, &piece, 256 * 1024).expect("kept");
    }
    assert_eq!(free(), all - 256);
    assert_eq!(
        room.keep(&mut body, &piece[..1], 256 * 1024),
        Err(Unkept::TooLarge)
    );
    assert_eq!((body.len(), free()), (256 * 1024, all - 256));

    let mut crowded = budget.room(Some("t-1".to_owned()));
    let mut second = bytes::BytesMut::new();
    let rest = vec![0_u8; MAX_TENANT_BODY_BYTES - 256 * 1024];
    crowded.keep(&mut second, &rest, usize::MAX).expect("kept");
    assert_eq!(
        crowded.keep(&mut second, &piece[..1], usize::MAX),
        Err(Unkept::NoRoom)
    );
    assert_eq!(second.len(), rest.len(), "a refused piece is not kept");
}

#[test]
fn room_is_charged_as_bytes_arrive_and_given_back() {
    let budget = Budget::new();
    let mut room = budget.room(Some("t-1".to_owned()));
    assert_eq!(
        budget.all.available_permits(),
        MAX_BUFFERED_BODY_BYTES / 1024
    );
    assert!(room.grow(1));
    assert!(room.grow(1_023), "the same kilobyte");
    assert_eq!(
        budget.all.available_permits(),
        MAX_BUFFERED_BODY_BYTES / 1024 - 1
    );
    assert!(room.grow(4 * 1024 * 1024));
    drop(room);
    assert_eq!(
        budget.all.available_permits(),
        MAX_BUFFERED_BODY_BYTES / 1024
    );
    assert!(budget.lock().is_empty());
}

#[test]
fn one_tenant_cannot_take_the_budget_from_the_others() {
    let budget = Budget::new();
    let mut greedy: Vec<_> = (0..8)
        .map(|_| budget.room(Some("t-1".to_owned())))
        .collect();
    let granted = greedy
        .iter_mut()
        .map(|room| room.grow(MAX_TENANT_BODY_BYTES / 4))
        .filter(|granted| *granted)
        .count();
    assert_eq!(granted, 4, "a tenant holds at most its share");
    let mut other = budget.room(Some("t-2".to_owned()));
    assert!(other.grow(MAX_TENANT_BODY_BYTES), "which leaves the rest");
    assert!(!other.grow(1), "and is refused at once past its own");
    greedy.truncate(3);
    assert!(
        budget.room(Some("t-1".to_owned())).grow(1024),
        "room a request gave back is there for the tenant's next"
    );
}

#[test]
fn the_whole_budget_binds_whatever_the_shares_say() {
    let budget = Budget::new();
    let tenants = MAX_BUFFERED_BODY_BYTES / MAX_TENANT_BODY_BYTES;
    let _full: Vec<_> = (0..tenants)
        .map(|tenant| {
            let mut room = budget.room(Some(format!("t-{tenant}")));
            assert!(room.grow(MAX_TENANT_BODY_BYTES));
            room
        })
        .collect();
    assert!(!budget.room(Some("t-late".to_owned())).grow(1));
    assert!(
        !budget.room(None).grow(1),
        "and nobody without a tenant has any"
    );
}
