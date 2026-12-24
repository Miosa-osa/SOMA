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

### Which journal the shipper sends first

The journals of earlier runs ship before the one being written, whatever their names say.
A journal is named by the clock, so one opened after the clock was set back is named before the ones that came first.
As first built the first name was sent first, and since the journal being written is never finished, the earlier lines then waited for the next restart.

### What the shipper does past a gap

A journal line that carried an offset and was skipped as unreadable leaves a gap the ingest protocol cannot declare.
Every batch after it is acknowledged below its first offset, the shipper treats that as a failed delivery and backs off, and its log line names a skipped line as a possible cause.
The lines after the gap do not ship until someone deals with it by hand.
This is a known limit, stated on `shipper::stalled`.

### When the feed refuses creates

`crates/soma-api/src/runner/key_follow.rs` holds the rule, which is one invariant.
The live key table is current up to the last moment every line since a completed snapshot was known to have been understood in order.

- A heartbeat moves that moment forward, and the end of a snapshot moves it to where the snapshot began.
  No other line does, because a change read from a backlog, or into a snapshot that is still open, says nothing of the changes behind it.
  As first built every line did, so a connection that kept dropping inside a snapshot made the table look fresh for good, with a revoked key still in it.
  This relies on the control plane sending its heartbeat every 5 seconds whether or not it has other lines to send.
- A line that cannot be used, because it cannot be read, is refused or has a `seq` that is not above the last one, puts the table in doubt.
  The moment then stands still until a full snapshot has ended, and the runner asks for one with `after=0`.
  A heartbeat that cannot be read, and an event of a kind the runner does not know, change nothing: they neither make the table current nor put it in doubt.
  So a control plane whose heartbeats all lack a usable `seq` has its creates refused once `feed_stale_after_seconds` is over.
- Every create, restore and fork on the runner is answered `503 feed_stale`, for every tenant, before a first snapshot has ended, once the table has not been current for `feed_stale_after_seconds` (15 minutes by default), and from the moment a snapshot is asked for over a lost line until it has ended.
- A `key_revoke` whose `key_hash` can be read is applied at once to the live table and to a snapshot being read, whatever else is wrong with its line, its `seq` included.
  As first built one whose `seq` was not above the last was dropped and never asked for again.
- A `key_revoke` whose key cannot be read, and outside a snapshot a `tenant_policy` or `key_upsert` that cannot be used, a `seq` that is not above the last one included, may leave withdrawn access in force, so they make the runner ask at once.
  Any other lost line makes it ask at most once a minute, because a control plane that keeps sending one would otherwise cost a snapshot, and refused creates, each time.
  The first line after the minute, a heartbeat included, brings about one that had to wait, so a revoke lost in a line that names nothing can go unnoticed for about a minute.
  Startup counts as asking, because the first connection asks for everything.
- A line whose `seq` goes backwards, or that runs past 64 KiB without an end, also ends the connection.
- A snapshot replaces the live table whole, or is given up and changes nothing.
  It is given up when its connection ends, when a line that names itself the beginning or the end of a snapshot cannot be used, and when it has lost a line that names nothing and is still open five minutes after it began.
  Every connection after that asks for everything until a snapshot has ended, because what the snapshot held has reached no table; the runner waits up to 5 seconds before each such connection.
- Inside a snapshot a `tenant_policy` or `key_upsert` that cannot be used takes the tenant or key it names out of the table being built, also when the snapshot listed it before, and so refuses it.
  As first built the earlier record stayed, and it could be the wider one.
- A key the table does not hold is answered `401` only once a snapshot has ended, and `503 feed_stale` before that.
  As first built a change that landed on the table first was enough, so after a lost `snapshot_begin` at startup valid keys were answered `401`.

Known limits, each following from a line that names nothing, or from a stream that hides a fault:

- The end of a snapshot settles a line inside it that names nothing, or names a `key_upsert` or `tenant_policy` but no key or tenant, because a line that is part of every snapshot would otherwise cost one each minute.
  A revoke or a narrower record lost that way stays lost until the next snapshot, if the snapshot listed the key.
  So does a `snapshot_begin` lost that way while an earlier snapshot was still open, and the two are then read as one.
- After an end lost that way, a suspension or a new limit takes up to five minutes and one more snapshot to come into force.
- A control plane that needs more than five minutes for a snapshot, and has a line that names nothing in each, never completes one, and creates stay refused.
  So does one with a line past 64 KiB in each.
- A control plane that starts its numbering again without a snapshot, and passes the runner's last `seq` before the runner reads a line of the new numbering, skips the lines between, and nothing in the stream shows it.

One bad line for one tenant therefore stops creates for all tenants until the control plane has sent a whole snapshot again.

### What the intake holds

- Request bodies that the runner reads whole are charged to a budget of 256 MiB, of which one tenant may hold 64 MiB.
  A body is charged as its bytes arrive, and a request that finds no room is answered `429 runtime_busy` with `Retry-After: 0` at once.
- The QUIC listener answers a first packet from an address it has not validated with a retry, and counts a connection against the connection limits only when the client comes back from that address.

- An HTTP/3 frame other than DATA may have 16 KiB of payload, on a request stream and on the control stream alike.
  A longer one is refused at its header, before its payload is kept: a request stream is reset with `H3_EXCESSIVE_LOAD`, and a connection whose control stream carries one is closed.
  That is so before the headers, for the header block and inside a body that is read whole; inside a streamed upload the refusal ends the body, which is answered as an interrupted one, and in a request that is answered from its headers alone the frame is not read.
  `h3` 0.0.8 keeps such a frame until all of it has arrived, whatever length it declares and before any key is looked at, so as first built a client with no key could make the runner hold as much as it cared to send.
  The runner now gathers these frames itself and hands `h3` only whole ones, and DATA in pieces of at most 64 KiB.
- An encoded header block over 16 KiB is therefore reset, where it was answered `431`; one that is within the limit and decodes to more is still answered `431`.
- A frame that `h3` reads by its content and whose length does not match that content is refused with `H3_FRAME_ERROR`, because `h3` would wait past its end.
- The headers of an HTTP/3 request must arrive within 30 seconds, as those of an HTTP/1.1 request must, or its stream is reset with `H3_REQUEST_INCOMPLETE`.
- A client may have 16 streams open that only it sends on, and no QUIC datagrams are accepted, because nothing reads them.
- A connection on which 1,024 streams ended without a request takes no more requests, because `h3` remembers each of them for as long as the connection lasts.
  The client is sent a GOAWAY that names the first stream that is not served, that stream and later ones are reset with `H3_REQUEST_REJECTED`, which `h3` does without remembering them, and requests already being served are answered.
  The runner leaves it to the client to close the connection, as RFC 9114 section 5.2 has it do, and the idle limit ends one that carries nothing: closing it would discard answers that have not reached the client.
  A client that disregards the GOAWAY keeps its one place under the connection limits, as any open connection does, and is served nothing on it.
  A request whose headers arrived whole and are malformed or too large does not count, because `h3` forgets its stream.
- HTTP/1.1 and HTTP/2 needed no such change.
  By a reading of the source of `hyper` 1.11.1 and `h2` 0.4.19, header blocks, continuation frames, chunk framing and trailers are bounded there, and no test here covers that.
- The bounds on a multipart body, which every transport shares, are in [ADR 0056](0056-runner-serves-the-platform-file-contract.md).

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

As first built, all calls forwarded to one owner shared one HTTP/2 connection, and with it everything that could stop or end that connection.
Clients of one tenant could do either to every other tenant's forwarded answers from that owner, in three ways.

- The connection had room for 5 MiB in flight against 2 MiB for each answer, so three clients that stopped reading used it up, and every other caller got a status line with no body until they left.
- `h2` 0.4.19 charges every unread DATA frame that is not a stream's last and is shorter than 256 bytes the difference to 256, against a budget of half the connection window, and closes the connection when it runs out.
  An event of a command's stream with one byte of output is a frame of 34 bytes, so widening the connection window to 256 MiB, which this record first decided, still let about 40 unread streams of such events close it.
- `h2` remembers 50 streams it reset, for a second each, and closes the connection once 1024 frames have arrived for streams it has forgotten.
  Every client that leaves a forwarded download resets a stream, so a few hundred of them did.

No setting makes one connection hold for 512 calls, by a reading of the source of that version.
Each time a slow reader takes a frame, the owner is granted that many bytes and cuts its next event to fit, so small events can end up as frames of one byte, which cost 255 times their length.
512 calls would then have to share the largest budget `h2` can be given, half of 2^31 - 1, at no more than 8 KiB in flight each, and frames that arrive for a stream just reset are charged and never credited back.

- Each forwarded call therefore has a connection to the owner of its own while it lasts.
  A connection is used again only after an answer that was passed on whole, which leaves nothing unread and nothing in flight on it; one whose answer was given up is closed.
  Whatever a call does to its connection, no other call is on it.
- At most 512 calls are sent to one owner at once, as before, and a further one waits.
- An answer may have 64 KiB in flight, where it had 512 KiB, which bounds one forwarded download to 64 KiB for each round trip between the two runners.
  The connection window is 32 MiB, only for the budget `h2` derives from it: 65,536 frames of one byte cost 65,536 * 255 = 16,711,680, which is within 16,777,216, so an unread answer never closes its own connection either.
- At most 32 MiB of unread bytes are therefore in flight from one owner.
  What `h2` keeps for each frame comes on top, and is what its budget stands for: up to 16 MiB for a call whose output arrives in frames of one byte, and about 0.4 MiB for one with unread events of 34 bytes.
  Each answer also keeps up to 17 frames of at most 16 KiB in the relay, and what the public listener has buffered for it, which is up to 4 MiB on HTTP/2.
  All of that but one frame stays until the client's own stream ends, also after the stall limit below has freed the call's place, so the 512 calls do not bound it.
- The price is a TCP and mutual TLS handshake for a call that finds no idle connection: the first ones, those of a burst, and one after each answer that was given up.
  An owner closes a connection that was idle for 300 seconds, as before.
- It is also paid in descriptors: up to 512 for each owner on the runner that forwards, and up to 512 for each forwarding runner on the owner, where one connection had carried them all.
  They count under neither of the public listener's connection limits, one client's connection can ask for all of them, and the connections of a burst stay open until they were idle for 300 seconds.
  A process under the usual soft limit of 1024 could therefore be made to run out, and it then fails accepts, file opens and new links for every tenant.
- A starting runner on Linux therefore raises its soft `RLIMIT_NOFILE` to the hard limit, as the network broker does.
  Its connections may need `max_connections` and 1024 for each configured peer, which is 17,408 with the default of 16,384 and one peer, and its machines, tunnels and files need more on top.
  When the limit stays below what the connections may need, the runner writes a warning and starts: the hard limit is the operator's to raise.
- An answer may wait for its client for 120 seconds, added up over all of its frames, and has the whole limit again for each 4 MiB the client has taken.
  This is the floor the owner holds a download to, so a large file may take as long as it needs and a client that takes a little now and then may not.
- Past the limit the stream to the owner is reset and the client's answer is cut short.
  The owner takes that as a client that left: a download ends, and a command runs to its end and is journaled with status 200, where one stalled at the owner itself is journaled with 408.

The code is in `crates/soma-api/src/runner/peers.rs`, `crates/soma-api/src/runner/peers/relay.rs`, `crates/soma-api/src/runner/limits.rs` and `crates/soma-api/src/runner/descriptors.rs`.
Two limits remain.
A caller past the 512 calls one owner is sent at once waits until one of them ends, whichever tenants they belong to.
A client connection whose client stopped reading keeps its own place under the listener's connection limits until the client closes it, because a connection that is shut down for being idle still waits for its requests, and a silent command may run for 24 hours.

An owner's answer whose HTTP/2 stream was reset with `NO_ERROR` is passed on as cut short; before, it reached the client as a complete body.
The same rule holds for a request body the public listener reads whole, which is then refused before its route runs.
Neither has a test of its own.

A request that falls back to this runner in the first two cases is answered by its own route, and every route that names a sandbox in its path checks the id's tag before anything else, which is what answers `421`.
`DELETE /api/v1/sandboxes/{id}/checkpoints/{checkpoint}` did not: it looked the checkpoint up in this runner's own index first, found nothing, and answered `404 CHECKPOINT_NOT_FOUND` for a checkpoint the owning runner still held.
It now checks the tag first.
A sandbox id in that path that does not parse is answered `400 INVALID_ID`, where it was `404 CHECKPOINT_NOT_FOUND`.

### What a call is told before a restarted runner has recovered its sandboxes

A runner that cannot list its state store in ten attempts serves without the sandboxes of its previous run and keeps trying.
As built before, only a restore and a fork were refused then ([ADR 0116](0116-runner-project-scope-and-lifetime-ledger.md)), and every other call on such a sandbox was answered `404`.
A caller that read a destroy's `404` as "gone" left the machine running until its lifetime ended.

- Until the recovery has succeeded, every call that names in its path a sandbox of this runner that it holds no record of is answered `429 runtime_busy` with `Retry-After: 0`, before its body is looked at.
  A sandbox that never existed is answered the same, because the runner cannot tell the two apart yet.
  One created since the restart is on record and is served.
- The removal of a checkpoint that states its sandbox and its state digest is still served to a key that is not limited to projects, because the store alone decides it.
  Any other removal that would be answered `404 CHECKPOINT_NOT_FOUND` because the index or the sandbox's project is still to be read back is answered `429 runtime_busy` instead.
  So is one that names its sandbox and leaves out the state digest, which the index supplies once it is read back; it was answered `400 INVALID_PARAM`, not retryable.
- The list of sandboxes is not refused: it names only those the runner has on record, so until the recovery it leaves the others out.
- A call refused this way writes no journal entry.

The rule is `Runner::awaits_recovery` in `crates/soma-api/src/runner/service/recovery.rs`.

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
- A control plane that sends a revoke the runner cannot read, or a line that is not JSON, stops creates on that runner until a full snapshot has ended; it does not stop commands on sandboxes that already run.
- `feed_age_ms` in `/healthz` is now the time since the key table was last current, so it grows during a long snapshot and after a lost line, where any line used to reset it.
- A control plane that sends no heartbeat, or no snapshot, has its creates refused, where a stream of changes used to be enough.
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
- `batches_past_a_gap_in_the_offsets_are_stalled_ones` covers the shipper past a gap, and `an_unshipped_epoch_ships_before_the_current_one_whatever_its_name` the order of the journals.
- `no_stream_makes_the_runner_keep_what_a_frame_declares` in `crates/soma-api/tests/runner/h3_bounds.rs` covers the HTTP/3 bounds with raw frames over QUIC on loopback, on request streams and the control stream, and the streams that end without a request.
  It also checks that a create begun before the limit on such streams is reached is answered after it, and that a later request is rejected.
- `a_request_whose_headers_do_not_arrive_in_time_is_reset` covers the 30 seconds for headers with a clock moved forward; the number of client streams and the refusal of datagrams have no test, and nothing here was run on KVM.
- `what_the_table_serves_was_true_when_it_was_last_current_and_it_always_recovers` in `crates/soma-api/src/runner/key_follow_model_tests.rs` covers the feed's invariant.
  It plays random orders of good, unreadable and regressed lines, dropped connections, restarted numbering and unfinished snapshots, and checks after each line that every key served was valid when the table was last current, and at the end that the table recovers.
  It leaves out the known limits above, tenant policies and lines that never end.
  `key_follow_tests.rs` and `feed_tests.rs` beside it cover the cases one at a time, tenant policies and endless lines included.
  All of these run against the key table and with no control plane, and the wait between connections has no test.
- `one_tenant_cannot_take_the_budget_from_the_others` and `the_whole_budget_binds_whatever_the_shares_say` cover the body budget.
- `a_command_the_owner_took_and_never_answered_is_not_sent_to_the_owner_again` in `crates/soma-api/tests/runner/forward_unanswered.rs` covers the forward, against an owner on mTLS and HTTP/2 that counts the request and resets its stream.

- `answers_nobody_reads_neither_starve_nor_cut_the_others`, `answers_given_up_do_not_cut_the_others` and `an_answer_nobody_reads_is_given_up_at_the_owner_and_cut_short_here` in `crates/soma-api/src/runner/peers/relay_tests.rs` cover the unread and the cancelled answers over mTLS and HTTP/2 on loopback, against an owner that never stops producing.
  The first holds 64 unread streams of large frames, 64 of 34-byte events and one of 1-byte frames, and the second gives up 300 downloads while the owner is sending; both failed on the shared connection.
  `a_reader_is_held_to_a_pace_and_not_to_each_frame_or_to_the_whole_answer` covers the pace on a paused clock.
  Neither ran between two real runners.
- `a_started_runner_may_use_every_descriptor_its_host_allows` in `crates/soma-api/tests/runner/descriptors.rs` covers the descriptor limit.
  Running a runner out of descriptors was not tried, and neither was the warning.
- `a_command_the_owner_took_and_never_answered_is_not_sent_to_the_owner_again` also covers the checkpoint delete under another runner's sandbox for a forward the owner never answered, and `a_delete_under_another_runners_sandbox_is_misdirected_not_missing` covers it for a forward that was not sent.
- `no_call_is_told_a_sandbox_or_checkpoint_is_gone_before_the_recovery` covers the calls before a recovery, against a fake store that cannot be listed.
  A recovery that ends while a removal is being looked up has no test: the removal reads whether one is pending before it reads the index.
- `a_restarted_runner_still_deletes_a_checkpoint_by_its_id_alone` and `an_indexed_checkpoint_the_host_no_longer_holds_is_dropped_and_the_rest_are_kept` cover the index against a fake store.
  The real store's listing was not run.
- `a_facade_that_cannot_list_checkpoints_keeps_the_ones_indexed_through_it` covers a facade that captures and inherits the trait's listing: it failed while the default answered an empty list.

The `error` event reaching a reader that starts reading again within the stall limit is not covered, and no test was found for the QUIC retry.
The author of this record did not rerun the tests above the two checkpoint entries, except the three on creates nobody waited for, those on unread and cancelled answers, the one on the descriptor limit and the one on calls before a recovery.
Those and the checkpoint tests were run when they were written, on a host without `/dev/kvm`.
Nothing was run on KVM, and no control plane was run against this build.
