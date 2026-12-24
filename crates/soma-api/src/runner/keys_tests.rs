use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

use super::{FeedViolation, KeyTable, Projects, Refusal};
use crate::runner::feed::FeedEvent;
use crate::runner::journal::ExpireReason;

pub(crate) const TOKEN: &str = "msk_us_live_token";
pub(crate) const TENANT: &str = "0b0c3a52-6a7e-4d39-9f1e-3c4d5e6f7a8b";

pub(crate) fn hash_of(token: &str) -> String {
    Sha256::digest(token.as_bytes())
        .iter()
        .fold(String::with_capacity(64), |mut hex, byte| {
            use std::fmt::Write as _;
            let _written = write!(hex, "{byte:02x}");
            hex
        })
}

pub(crate) fn event(line: &str) -> FeedEvent {
    FeedEvent::parse(line).expect("a valid feed line")
}

/// A table holding `TOKEN` for an enabled `TENANT`, reached by a complete snapshot.
pub(crate) fn enabled_table() -> KeyTable {
    let table = KeyTable::new();
    let now = Instant::now();
    for line in [
        r#"{"seq":1,"kind":"snapshot_begin"}"#.to_owned(),
        format!(
            r#"{{"seq":2,"kind":"key_upsert","key_hash":"{}","key_id":"k-1","tenant_id":"{TENANT}","user_id":null,"projects":"*","rate_per_s":null}}"#,
            hash_of(TOKEN)
        ),
        format!(
            r#"{{"seq":3,"kind":"tenant_policy","tenant_id":"{TENANT}","soma":true,"suspended":false,"max_concurrent_share":null}}"#
        ),
        r#"{"seq":4,"kind":"snapshot_end"}"#.to_owned(),
    ] {
        table.apply(&event(&line), now).expect("applies");
    }
    table
}

#[test]
fn a_completed_snapshot_admits_its_keys() {
    let table = enabled_table();

    let principal = table
        .admit(Some(&format!("Bearer {TOKEN}")))
        .expect("admitted");
    assert_eq!(principal.key.key_id, "k-1");
    assert_eq!(principal.key.tenant_id, TENANT);
    assert_eq!(principal.key.projects, Projects::All);
    assert_eq!(table.last_seq(), 4);
}

/// Before any snapshot has completed, a key cannot be judged: a valid key read as unknown would
/// look revoked to its client, so it is told to retry instead (SOMA#154).
#[test]
fn a_table_no_snapshot_has_completed_cannot_judge_a_key() {
    let table = KeyTable::new();
    assert_eq!(
        table.admit(Some(&format!("Bearer {TOKEN}"))).err(),
        Some(Refusal::NotLoaded)
    );
    assert_eq!(
        table.admit(Some("Bearer eyJhbGciOi")).err(),
        Some(Refusal::Unauthorized),
        "a token that is not a key is refused whatever the table holds"
    );

    let loaded = enabled_table();
    let now = Instant::now();
    loaded
        .apply(&event(r#"{"seq":10,"kind":"snapshot_begin"}"#), now)
        .expect("applies");
    assert!(
        loaded.admit(Some(&format!("Bearer {TOKEN}"))).is_ok(),
        "a later snapshot in progress keeps serving the table it will replace"
    );
}

#[test]
fn keys_inside_an_unfinished_snapshot_are_not_served() {
    let table = KeyTable::new();
    let now = Instant::now();
    table
        .apply(&event(r#"{"seq":1,"kind":"snapshot_begin"}"#), now)
        .expect("applies");
    table
        .apply(
            &event(&format!(
                r#"{{"seq":2,"kind":"key_upsert","key_hash":"{}","key_id":"k-1","tenant_id":"{TENANT}","user_id":null,"projects":"*","rate_per_s":null}}"#,
                hash_of(TOKEN)
            )),
            now,
        )
        .expect("applies");

    assert_eq!(
        table.admit(Some(&format!("Bearer {TOKEN}"))).err(),
        Some(Refusal::NotLoaded)
    );
}

#[test]
fn a_new_snapshot_drops_keys_it_no_longer_lists() {
    let table = enabled_table();
    let now = Instant::now();
    table
        .apply(&event(r#"{"seq":10,"kind":"snapshot_begin"}"#), now)
        .expect("applies");
    table
        .apply(&event(r#"{"seq":11,"kind":"snapshot_end"}"#), now)
        .expect("applies");

    assert_eq!(table.key_count(), 0);
    assert_eq!(
        table.admit(Some(&format!("Bearer {TOKEN}"))).err(),
        Some(Refusal::Unauthorized)
    );
}

#[test]
fn a_revoke_applies_at_once_even_mid_snapshot() {
    let table = enabled_table();
    let now = Instant::now();
    table
        .apply(&event(r#"{"seq":5,"kind":"snapshot_begin"}"#), now)
        .expect("applies");
    table
        .apply(
            &event(&format!(
                r#"{{"seq":6,"kind":"key_revoke","key_hash":"{}"}}"#,
                hash_of(TOKEN)
            )),
            now,
        )
        .expect("applies");

    assert_eq!(
        table.admit(Some(&format!("Bearer {TOKEN}"))).err(),
        Some(Refusal::Unauthorized)
    );
}

#[test]
fn refuses_tokens_that_are_not_bearer_msk_keys() {
    let table = enabled_table();

    for header in [
        None,
        Some("msk_us_live_token"),
        Some("Bearer eyJhbGciOi"),
        Some("Bearer msk_us_other"),
    ] {
        assert_eq!(table.admit(header).err(), Some(Refusal::Unauthorized));
    }
}

#[test]
fn a_disabled_suspended_or_unknown_tenant_is_forbidden() {
    for policy in [
        r#""soma":false,"suspended":false"#,
        r#""soma":true,"suspended":true"#,
    ] {
        let table = enabled_table();
        table
            .apply(
                &event(&format!(
                    r#"{{"seq":20,"kind":"tenant_policy","tenant_id":"{TENANT}",{policy},"max_concurrent_share":null}}"#
                )),
                Instant::now(),
            )
            .expect("applies");
        assert_eq!(
            table.admit(Some(&format!("Bearer {TOKEN}"))).err(),
            Some(Refusal::Forbidden)
        );
    }

    let table = KeyTable::new();
    table
        .apply(
            &event(&format!(
                r#"{{"seq":1,"kind":"key_upsert","key_hash":"{}","key_id":"k-1","tenant_id":"{TENANT}","user_id":null,"projects":"*","rate_per_s":null}}"#,
                hash_of(TOKEN)
            )),
            Instant::now(),
        )
        .expect("applies");
    assert_eq!(
        table.admit(Some(&format!("Bearer {TOKEN}"))).err(),
        Some(Refusal::Forbidden)
    );
}

#[test]
fn project_scope_is_enforced_only_for_a_named_project() {
    let table = KeyTable::new();
    table
        .apply(
            &event(&format!(
                r#"{{"seq":1,"kind":"key_upsert","key_hash":"{}","key_id":"k-1","tenant_id":"{TENANT}","user_id":"u-1","projects":["p-1"],"rate_per_s":5}}"#,
                hash_of(TOKEN)
            )),
            Instant::now(),
        )
        .expect("applies");
    table
        .apply(
            &event(&format!(
                r#"{{"seq":2,"kind":"tenant_policy","tenant_id":"{TENANT}","soma":true,"suspended":false,"max_concurrent_share":3}}"#
            )),
            Instant::now(),
        )
        .expect("applies");
    let principal = table
        .admit(Some(&format!("Bearer {TOKEN}")))
        .expect("admitted");

    assert!(principal.key.projects.reaches(Some("p-1")));
    assert!(!principal.key.projects.reaches(Some("p-2")));
    assert!(
        !principal.key.projects.reaches(None),
        "a sandbox in no project is outside a scoped key"
    );
    let placed = principal.key.projects.place(None).expect("placed");
    assert_eq!(
        (placed.project_id.as_deref(), placed.scope()),
        (None, Some("p-1")),
        "a create naming no project is confined to the key's only entry and names no project"
    );
    assert_eq!(principal.key.rate_per_second, Some(5));
    assert_eq!(principal.tenant.policy.max_concurrent_share, Some(3));
}

#[test]
fn rejects_a_malformed_hash_and_an_unopened_snapshot_end() {
    let table = KeyTable::new();

    assert_eq!(
        table.apply(
            &event(r#"{"seq":1,"kind":"key_revoke","key_hash":"ABC"}"#),
            Instant::now()
        ),
        Err(FeedViolation::MalformedKeyHash)
    );
    assert_eq!(
        table.apply(&event(r#"{"seq":2,"kind":"snapshot_end"}"#), Instant::now()),
        Err(FeedViolation::UnopenedSnapshot)
    );
}

#[test]
fn feed_age_counts_from_the_last_heartbeat() {
    let table = enabled_table();
    let applied = Instant::now();
    table
        .apply(&event(r#"{"seq":5,"kind":"heartbeat"}"#), applied)
        .expect("applies");

    assert_eq!(
        table.feed_age(applied + Duration::from_secs(7)),
        Duration::from_secs(7)
    );
    assert!(!table.refuses_creates(Duration::from_secs(7), applied));
    assert!(KeyTable::new().refuses_creates(Duration::from_secs(7), applied));
}

#[test]
fn the_reap_reason_follows_the_published_policy_only() {
    let table = enabled_table();
    assert_eq!(table.reap_reason(TENANT), None);
    assert_eq!(table.reap_reason("never-published"), None);
    for (seq, policy, reason) in [
        (
            5,
            r#""soma":false,"suspended":false"#,
            ExpireReason::SomaDisabled,
        ),
        (
            6,
            r#""soma":true,"suspended":true"#,
            ExpireReason::Suspended,
        ),
    ] {
        table
            .apply(
                &event(&format!(
                    r#"{{"seq":{seq},"kind":"tenant_policy","tenant_id":"{TENANT}",{policy},"max_concurrent_share":null}}"#
                )),
                Instant::now(),
            )
            .expect("applies");
        assert_eq!(table.reap_reason(TENANT), Some(reason));
    }
}
