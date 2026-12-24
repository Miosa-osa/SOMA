//! Plays random feeds against the table and checks the invariant `key_follow.rs` states.

use std::time::{Duration, Instant};

use super::super::{
    Basis, KeyTable,
    tests::{TENANT, hash_of},
};
use crate::runner::feed_client::LineReader;

const KEYS: usize = 3;
const LIMIT: Duration = Duration::from_mins(15);

/// Numbers that look random and are the same on every run.
struct Draw(u64);

impl Draw {
    fn below(&mut self, bound: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 8) % bound
    }
}

/// How a line arrives.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Fate {
    Good,
    /// Cut short, so that it names nothing.
    Garbled,
    /// A field other than its kind cannot be used.
    BadField,
    /// Its number goes backwards.
    Regressed,
}

/// A control plane, the runner's table, and what is true of each key.
struct World {
    table: KeyTable,
    draw: Draw,
    now: Instant,
    seq: u64,
    /// The changes since the numbering began, which a connection asks for by number.
    log: Vec<(u64, usize)>,
    /// The version of each key that is valid, if any, and when it last changed.
    truth: [Option<u64>; KEYS],
    changed: [Instant; KEYS],
    versions: u64,
    /// The keys whose line in a snapshot was bad, which refuses them until the next line.
    left_out: [bool; KEYS],
    connected: bool,
    /// A snapshot has begun since the last one that ended.
    unfinished: bool,
}

impl World {
    fn new(seed: u64) -> Self {
        let table = KeyTable::new();
        let now = Instant::now();
        Self {
            table,
            draw: Draw(seed),
            now,
            seq: 0,
            log: Vec::new(),
            truth: [Some(0); KEYS],
            changed: [now; KEYS],
            versions: 0,
            left_out: [false; KEYS],
            connected: false,
            unfinished: false,
        }
    }

    fn token(key: usize) -> String {
        format!("msk_{key}")
    }

    /// The fields after the number of the line that states `version` of `key`.
    fn stated(key: usize, version: Option<u64>) -> String {
        let hash = hash_of(&Self::token(key));
        version.map_or_else(
            || format!(r#""kind":"key_revoke","key_hash":"{hash}""#),
            |version| {
                format!(
                    r#""kind":"key_upsert","key_hash":"{hash}","key_id":"{version}","tenant_id":"{TENANT}","user_id":null,"projects":"*""#
                )
            },
        )
    }

    /// Delivers one line, which ends the connection if the runner says so.
    fn deliver(&mut self, seq: u64, fields: &str, fate: Fate) {
        if !self.connected {
            return;
        }
        let line = match fate {
            Fate::Good => format!("{{\"seq\":{seq},{fields}}}\n"),
            Fate::Garbled => format!("{{\"seq\":{seq},{}\n", &fields[..9]),
            Fate::BadField if fields.contains("key_revoke") => {
                format!("{{\"seq\":{seq},\"kind\":\"key_revoke\",\"key_hash\":7}}\n")
            }
            Fate::BadField => {
                let fields = fields.replace(r#""projects":"*""#, r#""projects":7"#);
                format!("{{\"seq\":\"{seq}\",{fields}}}\n")
            }
            Fate::Regressed => format!("{{\"seq\":0,{fields}}}\n"),
        };
        let staging = self.table.read().staging.is_some();
        let current_at = self.table.read().current_at;
        for key in 0..KEYS {
            if fields.contains(&hash_of(&Self::token(key))) {
                self.left_out[key] = staging && fate == Fate::BadField;
            }
        }
        self.connected = LineReader::default()
            .push(line.as_bytes(), &self.table, self.now)
            .is_ok();
        if fate != Fate::Good {
            let moved = self.table.read().current_at != current_at;
            assert!(!moved, "a line that cannot be used made the table current");
        } else if fields.contains("snapshot_begin") {
            self.unfinished = true;
        } else if fields.contains("snapshot_end") && staging {
            self.unfinished = false;
        }
        self.check();
    }

    fn fate(&mut self, fields: &str, bad: bool) -> Fate {
        let fate = match self.draw.below(6) {
            0 => Fate::Garbled,
            1 => Fate::BadField,
            2 => Fate::Regressed,
            _ => Fate::Good,
        };
        // The end of a snapshot settles a line in it that names nothing, whatever the line was
        // (ADR 0112 records the limit), so only such an end is lost that way.
        let settled = self.table.read().staging.is_some() && !fields.contains("snapshot_end");
        if !bad || (fate == Fate::Garbled && settled) {
            return Fate::Good;
        }
        fate
    }

    fn send(&mut self, fields: &str, bad: bool) {
        self.seq += 1;
        let fate = self.fate(fields, bad);
        self.deliver(self.seq, fields, fate);
    }

    /// Publishes, narrows or revokes a key.
    fn change(&mut self) {
        let key = usize::try_from(self.draw.below(KEYS as u64)).expect("a key");
        self.versions += 1;
        self.truth[key] = (self.draw.below(2) == 0).then_some(self.versions);
        self.changed[key] = self.now;
        self.log.push((self.seq + 1, key));
        self.send(&Self::stated(key, self.truth[key]), true);
    }

    /// Sends every key, some of them in an older version first, and may be cut off anywhere.
    fn snapshot(&mut self, bad: bool) {
        self.send(r#""kind":"snapshot_begin""#, bad);
        for line in 0..=KEYS {
            if bad && self.draw.below(12) == 0 {
                self.connected = false;
            }
            if line == KEYS {
                break;
            }
            if self.draw.below(3) == 0 {
                self.send(r#""kind":"heartbeat""#, false);
            }
            if let Some(version) = self.truth[line] {
                // Not where the beginning was lost: the live table takes it for the moment
                // until the next line, which the check would see.
                if self.draw.below(3) == 0 && self.table.read().staging.is_some() {
                    self.send(&Self::stated(line, Some(u64::MAX)), false);
                }
                self.send(&Self::stated(line, Some(version)), bad);
            }
        }
        self.send(r#""kind":"snapshot_end""#, bad);
    }

    fn connect(&mut self, bad: bool) {
        self.table.begin_connection();
        self.connected = true;
        let after = self.table.last_seq();
        assert!(
            after == 0 || !self.unfinished,
            "what an unfinished snapshot said is skipped by number"
        );
        if after == 0 {
            self.snapshot(bad);
            return;
        }
        for (seq, key) in self.log.clone() {
            if seq > after {
                if bad && self.draw.below(6) == 0 {
                    self.connected = false;
                }
                let fields = Self::stated(key, self.truth[key]);
                let fate = self.fate(&fields, bad);
                self.deliver(seq, &fields, fate);
            }
        }
    }

    fn step(&mut self, bad: bool) {
        self.now += Duration::from_secs(1 + self.draw.below(if bad { 40 } else { 5 }));
        if !self.connected {
            // Changes made while nobody listens.
            if bad && self.draw.below(2) == 0 {
                self.change();
            } else {
                self.connect(bad);
            }
            return;
        }
        match self.draw.below(if bad { 9 } else { 1 }) {
            0..=2 => self.send(r#""kind":"heartbeat""#, bad),
            3..=5 => self.change(),
            6 => self.snapshot(bad),
            7 => self.connected = false,
            _ => {
                // A control plane that starts its numbering again, and says so with its next line.
                self.seq = 0;
                self.log.clear();
                self.send(r#""kind":"heartbeat""#, false);
            }
        }
        self.check();
    }

    /// Whatever the table admits was valid at the last moment it counts as current.
    fn check(&self) {
        let age = self.table.feed_age(self.now);
        let state = self.table.read();
        for key in 0..KEYS {
            let hash = crate::runner::ids::decode_sha256_hex(&hash_of(&Self::token(key)));
            let held = state.live.keys.get(&hash.expect("a hash"));
            if let Some(held) = held.filter(|_| state.basis != Basis::Unloaded) {
                let holds = self.truth[key].map(|version| version.to_string());
                assert!(
                    holds.as_ref() == Some(&held.key.key_id)
                        || self.now.duration_since(self.changed[key]) <= age,
                    "key {key} is served as {} in a table {age:?} old, and is {holds:?} for longer",
                    held.key.key_id
                );
            }
        }
    }
}

#[test]
fn what_the_table_serves_was_true_when_it_was_last_current_and_it_always_recovers() {
    for seed in 1..=400 {
        let mut world = World::new(seed);
        for _ in 0..60 {
            world.step(true);
        }
        // Once the feed behaves, whatever was lost is made good without any help.
        for _ in 0..200 {
            world.step(false);
        }
        assert!(
            !world.table.refuses_creates(LIMIT, world.now),
            "seed {seed}"
        );
        assert!(world.table.feed_age(world.now) <= Duration::from_secs(5));
        let state = world.table.read();
        for key in 0..KEYS {
            let hash = crate::runner::ids::decode_sha256_hex(&hash_of(&World::token(key)));
            let held = state.live.keys.get(&hash.expect("a hash"));
            let holds = world.truth[key].map(|version| version.to_string());
            assert!(
                held.map(|held| &held.key.key_id) == holds.as_ref()
                    || (held.is_none() && world.left_out[key]),
                "seed {seed}, key {key} is not {holds:?}"
            );
        }
    }
}
