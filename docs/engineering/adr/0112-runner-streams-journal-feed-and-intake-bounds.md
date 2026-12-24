# 0112 - How a runner stream ends, what its journal drops, when its feed refuses creates, and what its intake holds

Status: Proposed

## Context

The public runner changed several things a client or the control plane can observe, in the same rounds as [ADR 0080](0080-runner-project-scope-and-lifetime-ledger.md), and none had a record.
ADR 0080 keeps the project scope, the lifetime ledger and the hard deadline.
This record keeps the rest.

## Decision

### How a command stream ends

`crates/soma-api/src/runner/service/stream.rs` holds the rule for `POST /api/v1/sandboxes/{id}/exec/stream`.

- A reader that takes nothing for the stall limit of 120 seconds loses the output produced from then on.
- Such a stream no longer ends with `exit`.
  It ends with `event: error` carrying `408 STREAM_OUTPUT_DROPPED`, not retryable, with the command's exit code in `details.exit_code`, or with no closing event when the reader is still not reading.
- The journal entry of such a stream has status 408 and still records the exit code.
  Before, it had status 200.
- A client that closes the stream before the command ends is not a stalled reader.
  The command runs on, and its journal entry has status 200 with the command's exit code.

### What the journal drops

`crates/soma-api/src/runner/journal.rs` holds the rule.
At most 262,144 entries wait for the journal's writer.
An entry beyond that is dropped and counted, and the writer reports the count.
The queue grows only while the disk refuses writes, so this bounds what a full disk costs the runner in memory, and it loses lines of usage for as long as the disk stays full.

### What the shipper does past a gap

A journal line that carried an offset and was skipped as unreadable leaves a gap the ingest protocol cannot declare.
Every batch after it is acknowledged below its first offset, the shipper treats that as a failed delivery and backs off, and its log line names a skipped line as a possible cause.
The lines after the gap do not ship until someone deals with it by hand.
This is a known limit, stated on `shipper::stalled`.

### When the feed refuses creates

`crates/soma-api/src/runner/feed_client.rs` holds the rule.

- An event that takes access away, and that cannot be read or applied, ends the feed connection and marks the key table as needing a full resync.
  A `key_revoke` always counts; a `tenant_policy` and a `key_upsert` count outside a snapshot.
- Until the next full snapshot has ended, every create, restore and fork on the runner is answered `503 feed_stale`, for every tenant.
- Inside a snapshot an unreadable `tenant_policy` or `key_upsert` is skipped, which leaves that key or tenant out of the table and so refuses it.

One bad line for one tenant therefore stops creates for all tenants until the control plane has sent a whole snapshot again.

### What the intake holds

- Request bodies that the runner reads whole are charged to a budget of 256 MiB, of which one tenant may hold 64 MiB.
  A body is charged as its bytes arrive, and a request that finds no room is answered `429 runtime_busy` with `Retry-After: 0` at once.
- The QUIC listener answers a first packet from an address it has not validated with a retry, and counts a connection against the connection limits only when the client comes back from that address.

### What a forwarded call that was never answered is told

A runner asked about another runner's sandbox passes the call to its owner over a peer link.
As built before, every failure of that forward was answered `421 misdirected` with the owner's address, which tells the caller to send the same request to the owner.
A command names no operation of its own on the runner, so a caller that followed a `421` for a command the owner had already started ran it twice.
`Peers::forward` in `crates/soma-api/src/runner/peers.rs` now says which of three things happened.

- The request was not sent, because no peer is configured, the link could not be opened or the request could not be built: `421` as before.
- The request was handed to a live link and never answered, and its method is one that may be sent again (`GET`, `HEAD`, `PUT`, `DELETE`, `OPTIONS`, `TRACE`): `421` as before.
- The request was handed to a live link and never answered, and its method is any other, which is every `POST` and `PATCH`: `502` with the platform error code `FORWARD_OUTCOME_UNKNOWN`, `retryable` false, and the owner's address in `details.runner_url` and in the `soma-runner-url` header.

`FORWARD_OUTCOME_UNKNOWN` is a new runner error code.
The runner cannot tell a request the owner received from one that never left: a link that died while idle is found dead only when the next request is written to it, so a `POST` that never reached the owner is answered `502` too.
`docs/product/reference/api-surface.md` states the rule for callers.

## Consequences

- A client of `exec/stream` must treat `STREAM_OUTPUT_DROPPED` as a command that ran, with the exit code given, and whose output is incomplete.
  A client that waited only for `exit` must also end on `error`.
- A caller that receives `502 FORWARD_OUTCOME_UNKNOWN` reads the sandbox's state at the owner before it sends the request again; a caller that treated every forward failure as `421` must add that case.
- Usage read from the journal is short by the dropped entries after a full disk, and the only trace is the writer's count on standard error.
- A control plane that sends a revoke the runner cannot read stops creates on that runner until its next snapshot; it does not stop commands on sandboxes that already run.
- A tenant that sends many large bodies at once receives `429 runtime_busy` while other tenants are served.
- A QUIC client pays one more round trip on its first connection.

## Upgrade and rollback

The journal's line format and the feed protocol are unchanged, so a runner of either build reads what the other wrote.
A runner built before this change journals a stalled stream with status 200, so a reader of the journal cannot tell from an older line whether output was dropped.
The lifetime ledger's rule is in ADR 0080.

## Evidence

The authors of the changes reported these tests as passing against a fake facade.

- `a_stream_that_dropped_output_for_a_stalled_reader_does_not_end_as_a_whole_one` and `a_reader_that_leaves_does_not_stop_the_command_or_its_paperwork` cover the stream; the stall limit is 200 milliseconds in tests only.
- `an_entry_past_the_queue_bound_is_dropped_and_the_queue_recovers` covers the journal.
- `batches_past_a_gap_in_the_offsets_are_stalled_ones` covers the shipper.
- `an_unappliable_revoke_forces_a_full_resync` covers the feed.
- `one_tenant_cannot_take_the_budget_from_the_others` and `the_whole_budget_binds_whatever_the_shares_say` cover the body budget.
- `a_command_the_owner_took_and_never_answered_is_not_sent_to_the_owner_again` in `crates/soma-api/tests/runner/forward_unanswered.rs` covers the forward, against an owner on mTLS and HTTP/2 that counts the request and resets its stream.

The `error` event reaching a reader that starts reading again within the stall limit is not covered, and no test was found for the QUIC retry.
The author of this record did not rerun the tests.
Nothing was run on KVM, and no control plane was run against this build.
