//! What a lost feed line costs, one case at a time. `key_follow_model_tests.rs` mixes them.

use std::time::{Duration, Instant};

use super::super::{
    KeyTable, Refusal,
    tests::{TENANT, TOKEN, enabled_table, hash_of},
};
use crate::runner::feed_client::LineReader;

/// A line that is not JSON may have been a revoke. It forces a resync, but a control plane that
/// keeps sending it does not get a new one each time, and cannot keep the snapshot from landing.
#[test]
fn a_line_nobody_can_read_forces_a_resync_but_not_one_for_every_copy() {
    let table = enabled_table();
    let start = Instant::now();
    let push = |lines: &str, after: u64| {
        LineReader::default().push(lines.as_bytes(), &table, start + Duration::from_secs(after))
    };

    assert!(push("{\"seq\":5,\"kind\":\"key_rev\n", 0).is_err());
    assert!(table.resync_required(), "creates are refused");
    assert_eq!(
        table.last_seq(),
        0,
        "the next connection asks for everything"
    );

    // The same bad line opens the next connection, sits in its snapshot, and follows it.
    let snapshot = "oops\n{\"seq\":40,\"kind\":\"snapshot_begin\"}\noops\n{\"seq\":41,\"kind\":\"snapshot_end\"}\n";
    table.begin_connection();
    push(snapshot, 1).expect("a snapshot is on its way, so the line costs no other");
    assert!(!table.resync_required(), "the snapshot ended the resync");
    assert!(table.admit(Some(&format!("Bearer {TOKEN}"))).is_err());

    push("oops\n{\"seq\":42,\"kind\":\"heartbeat\"}\n", 2).expect("too soon for a second resync");
    assert!(!table.resync_required(), "creates go on");
    assert!(
        push("{\"seq\":43,\"kind\":\"heartbeat\"}\n", 61).is_err(),
        "the resync that had to wait needs no second bad line"
    );
    assert!(table.resync_required());
}

/// A snapshot replaces the whole table, so it settles what was lost before it.
#[test]
fn a_snapshot_pays_the_resync_a_lost_line_owes() {
    let table = KeyTable::new();
    let now = Instant::now();
    let snapshot = "oops\n{\"seq\":1,\"kind\":\"snapshot_begin\"}\n{\"seq\":2,\"kind\":\"snapshot_end\"}\n{\"seq\":3,\"kind\":\"heartbeat\"}\n";
    LineReader::default()
        .push(snapshot.as_bytes(), &table, now)
        .expect("a runner that has just started still loads its table");
    assert!(!table.resync_required());
}

/// These lines used to end the connection before anything was owed, and the next connection
/// asked from the same sequence and met them again.
#[test]
fn a_line_that_is_not_utf8_or_never_ends_forces_a_resync_once_a_minute() {
    for bad in [b"\xff\n".to_vec(), vec![b'x'; 65 * 1024]] {
        let table = enabled_table();
        let start = Instant::now();
        let push = |lines: &[u8], after: u64| {
            LineReader::default().push(lines, &table, start + Duration::from_secs(after))
        };
        let snapshot =
            b"{\"seq\":40,\"kind\":\"snapshot_begin\"}\n{\"seq\":41,\"kind\":\"snapshot_end\"}\n";

        assert!(push(&bad, 0).is_err());
        assert!(table.resync_required(), "creates are refused");
        assert_eq!(table.last_seq(), 0, "the next connection gets past it");
        table.begin_connection();
        push(snapshot, 1).expect("the snapshot lands");

        let _too_soon = push(&bad, 2);
        assert!(!table.resync_required(), "no second one in the minute");
        assert_eq!(table.last_seq(), 41);
        assert!(push(&bad, 61).is_err());
        assert!(table.resync_required(), "the owed one is forced after it");
    }
}

/// The lost line may have opened the very snapshot the runner waits for.
#[test]
fn a_resync_whose_snapshot_never_opened_is_forced_again() {
    for begin in ["oops", r#"{"kind":"snapshot_begin"}"#] {
        let table = enabled_table();
        let start = Instant::now();
        let push = |lines: &str, after: u64| {
            LineReader::default().push(lines.as_bytes(), &table, start + Duration::from_secs(after))
        };
        assert!(push("oops\n", 0).is_err());
        table.begin_connection();
        push(
            &format!("{begin}\n{{\"seq\":41,\"kind\":\"snapshot_end\"}}\n"),
            1,
        )
        .expect("too soon to ask again");
        assert!(table.resync_required(), "nothing has replaced the table");
        assert!(push("{\"seq\":42,\"kind\":\"heartbeat\"}\n", 62).is_err());
        assert_eq!(table.last_seq(), 0, "a snapshot is asked for again");
    }
}

/// Until a snapshot ends, what follows its lost end changes only the table being built.
#[test]
fn what_follows_a_lost_snapshot_end_is_asked_for_again() {
    let suspended = format!(
        "{{\"seq\":10,\"kind\":\"snapshot_begin\"}}\noops\n{{\"seq\":12,\"kind\":\"tenant_policy\",\"tenant_id\":\"{TENANT}\",\"soma\":true,\"suspended\":true,\"max_concurrent_share\":null}}\n"
    );
    let heartbeat = |seq: u64| format!("{{\"seq\":{seq},\"kind\":\"heartbeat\"}}\n");
    let start = Instant::now();
    let push = |table: &KeyTable, lines: &str, after: u64| {
        LineReader::default().push(lines.as_bytes(), table, start + Duration::from_secs(after))
    };

    let table = enabled_table();
    push(&table, &suspended, 0).expect("the end may still come");
    table.begin_connection();
    assert_eq!(table.last_seq(), 0, "a new connection asks for everything");
    assert!(
        push(&table, &heartbeat(13), 1).is_err(),
        "and one that brings no snapshot either does not settle it"
    );

    let table = enabled_table();
    push(&table, &suspended, 0).expect("the end may still come");
    push(&table, &heartbeat(13), 299).expect("a long snapshot is left to finish");
    assert!(
        push(&table, &heartbeat(14), 300).is_err(),
        "a connection that stays up does not keep it open for good"
    );
    assert!(table.resync_required());
}

fn bearer() -> String {
    format!("Bearer {TOKEN}")
}

fn upsert(seq: u64, projects: &str) -> String {
    format!(
        r#"{{"seq":{seq},"kind":"key_upsert","key_hash":"{}","key_id":"k-1","tenant_id":"{TENANT}","user_id":null,"projects":{projects},"rate_per_s":null}}"#,
        hash_of(TOKEN)
    )
}

/// A snapshot that opens and never ends used to make the table look fresh each time, and a change
/// read from a backlog still does not say that the ones behind it have been read.
#[test]
fn only_a_heartbeat_or_a_finished_snapshot_makes_the_table_current() {
    let table = enabled_table();
    let start = Instant::now();
    let limit = Duration::from_mins(15);
    for minute in 1..=16 {
        table.begin_connection();
        let now = start + Duration::from_secs(minute * 60);
        let seq = table.last_seq() + 1;
        let line = if minute % 2 == 0 {
            format!("{{\"seq\":{seq},\"kind\":\"snapshot_begin\"}}\n")
        } else {
            upsert(seq, r#""*""#) + "\n"
        };
        let _ended = LineReader::default().push(line.as_bytes(), &table, now);
    }
    let end = start + Duration::from_mins(16);
    assert!(table.feed_age(end) > limit);
    assert!(table.refuses_creates(limit, end));
}

/// It was refused before anything looked at what it was, and never asked for again.
#[test]
fn a_revoke_numbered_below_the_last_line_is_applied_and_asks_for_a_snapshot() {
    let table = enabled_table();
    let start = Instant::now();
    let revoke = format!(
        "{{\"seq\":2,\"kind\":\"key_revoke\",\"key_hash\":\"{}\"}}\n",
        hash_of(TOKEN)
    );
    assert!(
        LineReader::default()
            .push(revoke.as_bytes(), &table, start)
            .is_err()
    );
    assert_eq!(
        table.admit(Some(&bearer())).err(),
        Some(Refusal::Unauthorized)
    );
    assert_eq!(table.last_seq(), 0, "the next connection gets the snapshot");

    // The same again soon after the snapshot ends the connection and costs no other for a minute.
    table.begin_connection();
    let snapshot =
        "{\"seq\":3,\"kind\":\"snapshot_begin\"}\n{\"seq\":4,\"kind\":\"snapshot_end\"}\n";
    let push = |lines: &str, after: u64| {
        LineReader::default().push(lines.as_bytes(), &table, start + Duration::from_secs(after))
    };
    push(snapshot, 1).expect("applies");
    assert!(push(&revoke, 2).is_err());
    assert_eq!(table.last_seq(), 4);
    assert!(!table.resync_required());
    assert!(push(&revoke, 61).is_err());
    assert_eq!(table.last_seq(), 0);
}

/// Its keys land on the live table one by one, and one that has not landed is not unknown.
#[test]
fn a_first_snapshot_whose_beginning_was_lost_judges_no_key() {
    let table = KeyTable::new();
    let now = Instant::now();
    let other = upsert(2, r#""*""#).replace(&hash_of(TOKEN), &hash_of("msk_other"));
    let lines = format!("{{\"kind\":\"snapshot_begin\"}}\n{other}\n");
    LineReader::default()
        .push(lines.as_bytes(), &table, now)
        .expect("the first snapshot is given a minute");
    assert_eq!(table.admit(Some(&bearer())).err(), Some(Refusal::NotLoaded));
    let later = now + Duration::from_secs(61);
    assert!(
        LineReader::default()
            .push(b"{\"seq\":3,\"kind\":\"heartbeat\"}\n", &table, later)
            .is_err()
    );
    assert_eq!(table.admit(Some(&bearer())).err(), Some(Refusal::NotLoaded));
}

/// The line that could not be used was the narrower one.
#[test]
fn a_bad_line_in_a_snapshot_takes_out_what_the_snapshot_listed_before() {
    let policy = |seq: u64, suspended: &str| {
        format!(
            r#"{{"seq":{seq},"kind":"tenant_policy","tenant_id":"{TENANT}","soma":true,"suspended":{suspended},"max_concurrent_share":null}}"#
        )
    };
    for (bad, refusal) in [
        (upsert(13, r#""none""#), Refusal::Unauthorized),
        (policy(13, r#""yes""#), Refusal::Forbidden),
    ] {
        let table = enabled_table();
        let lines = [
            r#"{"seq":10,"kind":"snapshot_begin"}"#.to_owned(),
            upsert(11, r#""*""#),
            policy(12, "false"),
            bad,
            r#"{"seq":14,"kind":"snapshot_end"}"#.to_owned(),
        ]
        .join("\n")
            + "\n";
        LineReader::default()
            .push(lines.as_bytes(), &table, Instant::now())
            .expect("the rest of the snapshot is used");
        assert_eq!(table.admit(Some(&bearer())).err(), Some(refusal));
        assert!(!table.resync_required());
    }
}

/// What the first one listed is no part of the second.
#[test]
fn two_snapshots_are_not_read_as_one_when_the_line_between_them_is_lost() {
    let table = KeyTable::new();
    let lines = [
        r#"{"seq":10,"kind":"snapshot_begin"}"#.to_owned(),
        upsert(11, r#""*""#),
        r#"{"seq":"12","kind":"snapshot_begin"}"#.to_owned(),
        r#"{"seq":13,"kind":"snapshot_end"}"#.to_owned(),
    ]
    .join("\n")
        + "\n";
    LineReader::default()
        .push(lines.as_bytes(), &table, Instant::now())
        .expect("the first snapshot is given a minute");
    assert_eq!(table.key_count(), 0);
    assert!(table.awaits_snapshot());
}

/// Dropped as a line of another numbering, it left the tenant admitted until the minute was over.
#[test]
fn a_policy_or_upsert_numbered_below_the_last_line_asks_for_a_snapshot_at_once() {
    let suspension = format!(
        r#"{{"seq":2,"kind":"tenant_policy","tenant_id":"{TENANT}","soma":true,"suspended":true,"max_concurrent_share":null}}"#
    );
    for withdrawn in [suspension, upsert(2, "[]")] {
        let table = enabled_table();
        let start = Instant::now();
        let push = |lines: &str, after: u64| {
            LineReader::default().push(lines.as_bytes(), &table, start + Duration::from_secs(after))
        };
        assert!(push("oops\n", 0).is_err());
        table.begin_connection();
        let kinds = [(40, "snapshot_begin"), (41, "snapshot_end")];
        let snapshot = kinds.map(|(seq, kind)| format!("{{\"seq\":{seq},\"kind\":\"{kind}\"}}\n"));
        push(&snapshot.concat(), 1).expect("the snapshot lands");

        assert!(push("{\"seq\":1,\"kind\":\"heartbeat\"}\n", 4).is_err());
        assert!(!table.resync_required(), "a heartbeat withdraws nothing");
        assert!(push(&(withdrawn + "\n"), 5).is_err());
        assert!(table.resync_required(), "creates are refused");
        assert_eq!(table.last_seq(), 0);
    }
}
