# 0084 - A sliding replay window for guest operations

Status: Proposed

Amends: [ADR 0021](0021-own-authenticated-control-lifecycle.md)

## Context

ADR 0021 makes every operation identity single-use within its authenticated session, and caps the ledger each peer keeps at 65,536 identities.
Reaching the cap is a lifecycle failure that poisons the session.

One Instance keeps one session for its whole life, and every command, file chunk, terminal read and workspace request spends one identity.
A healthy session that was used enough therefore ended, and the Instance with it.

## Decision

The ledger in `crates/soma-guest/src/control/operation_ledger.rs` is a sliding window that never refuses a fresh identity.

- The Launch identity stays spent for the whole session.
- The 65,535 most recent other identities stay spent, and admitting one more forgets the oldest.
- Reuse of an identity that is still remembered is a lifecycle failure that poisons the session, as before.
- The host and the guest run the same window.

The rule of ADR 0021 changes from "an identity is never reusable in a session" to "an identity is not reusable while it is the Launch identity or among the 65,535 most recent".
Refusing a replayed record remains the work of the authenticated channel, whose record counters are not changed here.

## Consequences

- A session no longer ends because of how many operations it has served.
- A host that names the same identity again after 65,535 others is admitted, and the operation runs a second time.
  The protection against a late result being taken for a later operation now depends on callers using fresh identities over that distance.
- The memory each peer spends on the ledger stays bounded.
- The wire format is unchanged.
- The guest side is part of the guest agent, which is built into each Generation.
  A Generation published before this change keeps the old agent, and its sessions still end at the old cap whatever the host runs, until the Generation is rebuilt.

## Evidence

The author of the change reported that the two ledger tests passed: `rejects_reuse`, and `a_session_outlives_the_window_and_still_refuses_recent_and_launch_identities`, which spends three windows of identities.
They exercise the ledger alone.
No session was driven past the old cap between a real host and guest, and nothing was run on KVM.
