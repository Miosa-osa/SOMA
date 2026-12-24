# 0112 - How a runner stream ends, what its journal drops, when its feed refuses creates, and what its intake holds

Status: Proposed

## Context

The public runner changed several things a client or the control plane can observe, in the same rounds as [ADR 0116](0116-runner-project-scope-and-lifetime-ledger.md), and none had a record.
ADR 0116 keeps the project scope, the lifetime ledger and the hard deadline.
This record keeps the rest.

## Decision

### How a command stream ends

`crates/soma-api/src/runner/service/stream.rs` holds the rule for `POST /api/v1/sandboxes/{id}/exec/stream`.

- A reader that keeps the stream waiting for the stall limit of 120 seconds, counted over all of its events together, loses the output produced from then on.
  Only time in which the stream's buffer is full counts, so a command that is silent for long costs its reader nothing.
  As first built, every event had that limit for itself, and a reader that took each one just in time held a finished command for hours.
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

### What the journal says of a create nobody waited for

A create whose client goes away before the answer writes its `create` line all the same, when the work it was waiting for ends.
The code is in `crates/soma-api/src/runner/service/create/`, and the line has the status the answer would have had.

- A client that goes away once the machine is up, for example while the command of a create with `run` is running, leaves a sandbox that lives its normal lifetime, and the line has status 201 with the sandbox's id.
- A client that goes away while the launch of such a create is under way leaves no sandbox: its place is given back at once, the machine is taken down when it comes up, and the line has status 503.
  It is asked to end once.
  When that destroy fails, the runner writes it to its log and asks no more: the machine runs on, in no listing and counted against no tenant, until its host has been idle for 30 minutes, or until a restarted runner recovers it under its tenant.
- A create sent with `wait_ready` false waits only for its launch to begin, and a client that goes away in that wait leaves a sandbox, so the line has status 201 unless the launch could not begin.

Before, none of these wrote a line, so a sandbox could be used and ended with no `create` in the journal.
A fork and a restore write no line, whether or not they are answered.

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

### What a forwarded answer nobody reads costs the others

All answers forwarded from one owner share one HTTP/2 connection.
As built before, the runner passed each on to its client without a limit on the wait, and the connection had room for 5 MiB in flight against 2 MiB for each answer.
Three clients that stopped reading used that room up, and every other caller's forwarded answer from that owner, of any tenant, was a status line with no body until they left.

- The connection now has room for as many answers as it carries at once: 512 KiB for each of 512, so at most 256 MiB is in flight on the link from one owner.
  That is not all the memory unread answers take: each also keeps up to 17 frames of at most 16 KiB in the relay, and what the public listener has buffered for it, which is up to 4 MiB on HTTP/2.
  All of that but one frame stays until the client's own stream ends, also after the stall limit below has freed the call's place on the link, so the 512 calls of one link do not bound it.
  An answer's own room went from 2 MiB to 512 KiB, which bounds one forwarded download to 512 KiB for each round trip between the two runners.
- An answer may wait for its client for 120 seconds, added up over all of its frames, and has the whole limit again for each 4 MiB the client has taken.
  This is the floor the owner holds a download to, so a large file may take as long as it needs and a client that takes a little now and then may not.
- Past the limit the stream to the owner is reset and the client's answer is cut short.
  The owner takes that as a client that left: a download ends, and a command runs to its end and is journaled with status 200, where one stalled at the owner itself is journaled with 408.

The code is in `crates/soma-api/src/runner/peers/relay.rs` and `crates/soma-api/src/runner/limits.rs`.
Two limits remain.
A caller past the 512 calls one link carries waits until one of them ends.
A client connection whose client stopped reading keeps its own place under the listener's connection limits until the client closes it, because a connection that is shut down for being idle still waits for its requests, and a silent command may run for 24 hours.

An owner's answer whose HTTP/2 stream was reset with `NO_ERROR` is passed on as cut short; before, it reached the client as a complete body.
The same rule holds for a request body the public listener reads whole, which is then refused before its route runs.
Neither has a test of its own.

A request that falls back to this runner in the first two cases is answered by its own route, and every route that names a sandbox in its path checks the id's tag before anything else, which is what answers `421`.
`DELETE /api/v1/sandboxes/{id}/checkpoints/{checkpoint}` did not: it looked the checkpoint up in this runner's own index first, found nothing, and answered `404 CHECKPOINT_NOT_FOUND` for a checkpoint the owning runner still held.
It now checks the tag first.
A sandbox id in that path that does not parse is answered `400 INVALID_ID`, where it was `404 CHECKPOINT_NOT_FOUND`.

### What the checkpoint index is

The runner keeps an index of the checkpoints its tenants captured through it, in memory, so a delete or a fork can name a checkpoint by its id alone and so a checkpoint keeps its sandbox's project after the sandbox's record is gone.
As built before, nothing but a capture added to it and nothing but a delete through the runner took away from it.
A restart emptied it, so a delete by id alone answered `404` for a checkpoint the host held; an entry whose checkpoint had left the host by another road, such as the loopback listener's discard, stayed for the life of the process.

- A recovery reads back what each sandbox it adopts has published, through `SandboxFacade::checkpoints`, and records each under the tenant label and the ledger's project of that sandbox.
  An entry a capture recorded is never replaced by one read back.
- A capture and a discard change the index when the host has answered them, also when the client went away first.
  Before, a checkpoint whose client had gone was published and could not be deleted by its id alone.
- Every five minutes the runner lists what the host holds for each sandbox in the index and drops the entries whose checkpoint is not there.
  The entries are read before the host is, an entry is dropped only if it is still the one that was read, and a sandbox whose list could not be read keeps its entries.
- An empty list from `SandboxFacade::checkpoints` is therefore a statement that the host holds none of that sandbox's checkpoints, and a facade that captures checkpoints must list them.
  The method is declared on `SandboxStorage`, the public trait every `SandboxFacade` implements.
  Its default cannot list, and now answers `Err(CheckpointFailure::Unsupported)` where it answered `Ok` with an empty list, which the runner treats as a list that could not be read: it reads nothing back through such a facade, without logging, and drops nothing indexed through it.
  That is a change of a public trait's default: an implementation outside this repository that captures checkpoints must override the listing.
  `Runner::prune_checkpoints` is the new public method the five-minute pass calls.
  That default was first written to answer an empty list, which emptied the index of a facade outside this repository that captures and discards and does not override the listing, so a delete by id answered `404 CHECKPOINT_NOT_FOUND` for checkpoints the host still held.
  The loopback listener answers `409 checkpoint_unsupported` to the list route and to a destroy with `discard_checkpoints` when the listing is `Unsupported`, and leaves `retained_checkpoints` out of any other destroy ([ADR 0093](0093-recorded-launch-shape-and-honest-checkpoint-lifecycle.md)).
  The local facade answers an empty list on a host with no checkpoint store, where it also refuses every capture, so its index has nothing to drop.

Both read the files a capture published and ask no machine's host.
A checkpoint whose sandbox was destroyed before the restart is not read back, because the host lists sandboxes and not checkpoints: it is reached, as before, by a delete or a fork that names its sandbox and state digest.
A sandbox the ledger does not know is recovered with no project, so its checkpoints are read back with none and answer only to an unscoped key, which is what its sandbox does.

## Consequences

- A client of `exec/stream` must treat `STREAM_OUTPUT_DROPPED` as a command that ran, with the exit code given, and whose output is incomplete.
  A client that waited only for `exit` must also end on `error`.
- A caller that receives `502 FORWARD_OUTCOME_UNKNOWN` reads the sandbox's state at the owner before it sends the request again; a caller that treated every forward failure as `421` must add that case.
- Usage read from the journal is short by the dropped entries after a full disk, and the only trace is the writer's count on standard error.
- A reader of the journal sees `create` lines with status 503 for creates whose client went away during the launch, where it saw none.
- A control plane that sends a revoke the runner cannot read stops creates on that runner until its next snapshot; it does not stop commands on sandboxes that already run.
- A tenant that sends many large bodies at once receives `429 runtime_busy` while other tenants are served.
- A QUIC client pays one more round trip on its first connection.
- A caller that read `404 CHECKPOINT_NOT_FOUND` from a sandbox-scoped checkpoint delete as "gone" was wrong whenever the forward had failed; it now receives `421` and sends the delete to the owner.
- Up to five minutes after a checkpoint leaves the host by another road, the runner's index still names it; a delete or a fork of it in that time is answered by the host, which says it is not there.

## Upgrade and rollback

The journal's line format and the feed protocol are unchanged, so a runner of either build reads what the other wrote.
A runner built before this change journals a stalled stream with status 200, so a reader of the journal cannot tell from an older line whether output was dropped.
The lifetime ledger's rule is in ADR 0116.

## Evidence

The authors of the changes reported these tests as passing against a fake facade.

- `a_stream_that_dropped_output_for_a_stalled_reader_does_not_end_as_a_whole_one`, `a_reader_that_takes_every_event_just_in_time_does_not_hold_a_finished_command` and `a_reader_that_leaves_does_not_stop_the_command_or_its_paperwork` cover the stream; the stall limit is 200 milliseconds in tests only.
- `an_entry_past_the_queue_bound_is_dropped_and_the_queue_recovers` covers the journal.
- `a_create_dropped_while_its_command_runs_keeps_the_sandbox_on_record`, `an_abandoned_create_takes_down_the_machine_it_was_building` and `an_early_create_dropped_before_its_answer_is_journaled` cover the line of a create nobody waited for.
- `batches_past_a_gap_in_the_offsets_are_stalled_ones` covers the shipper.
- `an_unappliable_revoke_forces_a_full_resync` covers the feed.
- `one_tenant_cannot_take_the_budget_from_the_others` and `the_whole_budget_binds_whatever_the_shares_say` cover the body budget.
- `a_command_the_owner_took_and_never_answered_is_not_sent_to_the_owner_again` in `crates/soma-api/tests/runner/forward_unanswered.rs` covers the forward, against an owner on mTLS and HTTP/2 that counts the request and resets its stream.

- `answers_nobody_reads_leave_room_on_the_link_for_one_that_is_read` and `an_answer_nobody_reads_is_given_up_at_the_owner_and_cut_short_here` in `crates/soma-api/src/runner/peers/relay_tests.rs` cover the unread answers over mTLS and HTTP/2 on loopback, against an owner that never stops producing.
  `a_reader_is_held_to_a_pace_and_not_to_each_frame_or_to_the_whole_answer` covers the pace on a paused clock.
  Neither ran between two real runners.
- `a_command_the_owner_took_and_never_answered_is_not_sent_to_the_owner_again` also covers the checkpoint delete under another runner's sandbox for a forward the owner never answered, and `a_delete_under_another_runners_sandbox_is_misdirected_not_missing` covers it for a forward that was not sent.
- `a_restarted_runner_still_deletes_a_checkpoint_by_its_id_alone` and `an_indexed_checkpoint_the_host_no_longer_holds_is_dropped_and_the_rest_are_kept` cover the index against a fake store.
  The real store's listing was not run.
- `a_facade_that_cannot_list_checkpoints_keeps_the_ones_indexed_through_it` covers a facade that captures and inherits the trait's listing: it failed while the default answered an empty list.

The `error` event reaching a reader that starts reading again within the stall limit is not covered, and no test was found for the QUIC retry.
The author of this record did not rerun the tests above the two checkpoint entries, except the three on creates nobody waited for.
Those and the checkpoint tests were run when they were written, on a host without `/dev/kvm`.
Nothing was run on KVM, and no control plane was run against this build.
