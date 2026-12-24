//! The full resync a feed line that could not be used owes, and when it is forced.

use std::time::{Duration, Instant};

/// The least time between two resyncs forced this way, and how long an awaited snapshot has to
/// open after such a line. It is also about how long a revoke lost in the second of two such lines
/// may go unnoticed, and is well below the 15 minutes for which a runner by default starts
/// sandboxes on a feed that has gone silent.
const INTERVAL: Duration = Duration::from_secs(60);

/// How long a snapshot that is open has to end after such a line, which may have been its end.
/// It is longer because a big snapshot that carries a bad line each time must be able to finish.
const OPEN_SNAPSHOT_LIMIT: Duration = Duration::from_mins(5);

#[derive(Debug, Default)]
pub(super) struct OwedResync {
    /// Since when a full snapshot is owed: a line was lost that may have been a revoke, or part of
    /// what makes a snapshot. The end of any snapshot pays it.
    since: Option<Instant>,
    /// When one was last forced.
    forced: Option<Instant>,
}

impl OwedResync {
    /// A snapshot has ended, and replaced whatever the lost line left behind.
    pub(super) fn settle(&mut self) {
        self.since = None;
    }

    /// A new connection gives an awaited snapshot its whole time again. `dropped` says that the
    /// last one ended inside a snapshot, whose events are owed as well.
    pub(super) fn reconnect(&mut self, dropped: bool, now: Instant) {
        if dropped || self.since.is_some() {
            self.since = Some(now);
        }
    }
}

impl super::KeyTable {
    /// Marks a new feed connection: the last one's half-built snapshot is forgotten.
    ///
    /// If a snapshot was still to come or to end, this connection asks for everything
    /// (`after=0`). What the half-built one held has reached no table, and it may include changes
    /// sent after an end that was lost, which asking from the last sequence would never bring back.
    pub fn begin_connection(&self) {
        let mut state = self.write();
        if state.awaits_snapshot() {
            state.last_seq = 0;
        }
        let dropped = state.staging.take().is_some();
        state.owed_resync.reconnect(dropped, Instant::now());
    }

    /// Whether a full snapshot is still to come, or has begun and not ended.
    #[must_use]
    pub fn awaits_snapshot(&self) -> bool {
        self.read().awaits_snapshot()
    }

    /// Records that a line was lost which only a full snapshot can make good.
    pub fn owe_resync(&self, now: Instant) {
        self.write().owed_resync.since.get_or_insert(now);
    }

    /// Whether to force the owed resync now, which the caller does with [`Self::require_resync`].
    ///
    /// One is forced at most once a minute, so a control plane that keeps sending such a line
    /// does not cost a snapshot, and refused creates, for each one. An owed one that comes too
    /// soon waits. It also waits for a snapshot that is still to come, or a line that is part of
    /// every one would keep it from ever being read, but only for so long: the lost line may have
    /// been the one that opens or ends that very snapshot.
    pub fn take_owed_resync(&self, now: Instant) -> bool {
        let mut state = self.write();
        let wait = if state.staging.is_some() {
            OPEN_SNAPSHOT_LIMIT
        } else if state.awaits_snapshot() {
            INTERVAL
        } else {
            Duration::ZERO
        };
        let passed = |since: Instant, limit| now.saturating_duration_since(since) >= limit;
        let owed = &mut state.owed_resync;
        let due = owed.since.is_some_and(|since| passed(since, wait))
            && owed.forced.is_none_or(|last| passed(last, INTERVAL));
        if due {
            owed.since = None;
            owed.forced = Some(now);
        }
        due
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::super::{
        KeyTable,
        tests::{TENANT, TOKEN, enabled_table},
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

        push("oops\n{\"seq\":42,\"kind\":\"heartbeat\"}\n", 2)
            .expect("too soon for a second resync");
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
                LineReader::default().push(
                    lines.as_bytes(),
                    &table,
                    start + Duration::from_secs(after),
                )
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
}
