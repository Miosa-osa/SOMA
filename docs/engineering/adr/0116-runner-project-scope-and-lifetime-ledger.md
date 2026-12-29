# 0116 - Runner project scope and the lifetime ledger

Status: Proposed

## Context

A runner API key can be limited to some of its tenant's projects.
The runner checked that scope when a sandbox was created, and afterwards compared only the tenant.
A key scoped to one project could therefore list, command, read, fork, restore and destroy the sandboxes of another project of the same tenant.

The runner also kept every lifetime in memory only.
The durable state store keeps a sandbox and its tenant label, but not its creation time, its deadline, its creating key or its project.
A restarted runner therefore gave every sandbox a fresh default lifetime, which dropped the tenant's hard cap and brought back an idle timeout the caller had turned off.

A call that held a sandbox also kept the reaper away from it at its hard deadline, so a reader that stopped reading without closing its connection could hold a sandbox past every limit.

## Decision

### Who a sandbox answers to

`Caller::owns` in `crates/soma-api/src/runner/owner.rs` is the rule, and the registry in `crates/soma-api/src/runner/sandboxes.rs` applies it wherever it looks a sandbox up for a key.

- A sandbox answers only to its own tenant and, within the tenant, only to a key whose project scope covers the project the sandbox was created in.
- A sandbox with no project answers to the keys of its tenant that are not limited to projects.
  A key limited to projects reaches it only when that key created it, or when the sandbox was placed in an entry of that key's scope.
  [ADR 0088](0088-runner-project-placement-and-project-ids.md) amends this record with that rule; as first written, this record said such a sandbox answered to every key of its tenant.
- A sandbox outside the key's scope is answered as one that does not exist.
- Fork, restore and checkpoint deletion can reach durable state without holding the sandbox, so they ask `Sandboxes::reach` in `crates/soma-api/src/runner/sandboxes/lifetime.rs` before they trust the tenant label.
- A fork is recorded in its source's project.
- The in-memory checkpoint index records the project of the sandbox a checkpoint was taken from, and an indexed checkpoint outside the key's scope is answered as absent.

One case is still authorized by the tenant label alone: a sandbox this runner holds no record of, whose checkpoint is not in the index.
The state store keeps no project, so there is nothing else to ask, and a restore on that path is recorded with no project.

### What survives a restart

`crates/soma-api/src/runner/ledger.rs` keeps one file per sandbox, `lifetimes/<sandbox-id>.json`, under the configured journal directory.

- An entry holds `tenant_id`, `key_id`, `project_id`, `created_unix_ms`, `idle_s`, `hard_deadline_unix_ms`, `tenant_deadline_unix_ms`, `cap_pending` and `written`.
- Deadlines are wall-clock times, because a monotonic instant means nothing to the next process.
  `written` is the moment of the write on that clock, with the kernel's boot id and how long the host had been up, suspended time included.
  A start on the same boot takes the time since the write from the host's uptime, so setting the wall clock moves no deadline.
  As first built only the wall clock counted: one set ahead while the service was down ended sandboxes early, and one set back let them outlive the tenant's cap by the step.
  An entry without `written`, which an earlier build or a host without `/proc` writes, is still read by the wall clock.
  An earlier build ignores the field.
- An entry is written to a temporary name and renamed, but not synced: a process restart keeps it, and a loss of power also loses the sandboxes it describes.
- An entry that is missing, longer than 4096 bytes, unparsable, or for another tenant counts as no entry.
- A sandbox recovered with no entry gets the runner's default idle timeout, no key and no project, and owes its tenant's lifetime cap from its first recovery.
  `cap_pending` keeps that debt across a second restart, until the tenant's policy has arrived.
- An entry is removed when its sandbox ends, and a recovery removes the entries of sandboxes the registry does not hold.
  A recovery keeps the entry of a sandbox whose record is there and could not be read.
- An entry that would be longer than 4096 bytes is not written, and the refusal is reported on standard error.
  Before, it was written and then read back as no entry.
- When an entry cannot be written, because it is too long or the write failed, any earlier entry for that sandbox is removed.
  After a restart the sandbox is then recovered as one with no entry, instead of from a key, project, scope and deadline that no longer hold.
- No ledger file is read or written while the registry's lock is held.
  A write takes the sandbox's state from the registry at the moment of the write, and one write runs at a time.

A runner that cannot create the directory still serves, reports the failure on standard error, and keeps no lifetimes.

A recovery that runs while the runner serves works from a listing that can be a moment old.
The registry remembers for ten minutes the identities its own creates reserved, and a recovery never adopts one of them.
A create that failed or was abandoned is therefore not brought back as a sandbox and counted against its tenant.
The identities of a restore and of a fork are not remembered this way, because they can name durable sandboxes a recovery should adopt.

A sandbox this runner holds no record of, restored through the tenant-label path above, gets the lifetime of a create that names no timeout: the tenant's default timeout, under the tenant's lifetime cap.
When the ledger has an entry for it, readable or not, that entry stays until the restore has succeeded, and a refused restore leaves it.
When it has none, one is written before the restore or the fork is launched, as for a create, and removed if that is refused, so a runner that stops meanwhile finds the key, project and lifetime at its next start.
While a runner serves before it could list the sandboxes of its previous run, a restore of a sandbox it holds no record of is answered `429 runtime_busy`, because a record made for it would keep the recovery from adopting the sandbox with the key, project and lifetime the ledger has for it.
A fork whose source it holds no record of is answered the same then, for every key and whether or not it states an `operation_id`.
The source's project is in the ledger and is not known before the recovery, so a key scoped to that project would be told `404`, and a fork served to any other key would be recorded in no project for its whole life.
A fork of a source the runner has on record is in that source's project and is served, with one exception.
When it states an `operation_id` and the runner holds no record of its new sandbox, it is answered `429 runtime_busy` too, because it may be the repeat of one that left that sandbox running.
As first written, this record let a fork that stated no `operation_id` through whatever its source, and a scoped key's fork received `404`.
[ADR 0112](0112-runner-streams-journal-feed-and-intake-bounds.md) extends the answer to the other calls that name such a sandbox.

The idle timer of a sandbox starts when its machine is up.
Before, it ran while the machine was built, and a sandbox whose launch took longer than its idle timeout was ended at the next sweep.

A tenant lifetime cap, a request timeout or an idle timeout too large to add to the clock counts as no deadline of that kind.
Before, the addition could panic the reaper.

### A destroy a restart cut off

The runner finishes it.
A sandbox whose record says that it is being ended is recovered as every other, with its owner and counted against its tenant.
Its hard deadline is moved to that moment when nobody is ending it any more, which `Engine::termination_interrupted` answers: whoever ends a sandbox holds its turn until the end is recorded, so a sandbox that is ending while its turn is free was left by a process that died or by a caller that gave up.
Nothing starts on it, as on any sandbox past its deadline, and every sweep sends the runner's own destroy until one has ended it, whether or not its owner asks again.
A destroy finishes any interrupted end, so this ends a sandbox whose stop, or whose suspension over the loopback listener, was cut off as well; one that published checkpoints is recorded as stopped and keeps them (ADR 0105).
A sandbox whose turn is held is left to the holder, which is a request to the loopback listener of this service, once it serves, or of another service on the same state root.
It keeps its own lifetime, and the engine refuses what conflicts with the end that is under way.
If the holder dies, the sandbox ends with that lifetime, by its owner's destroy or after the next restart.
As first built the phase alone decided, and the runner's destroy could take the record from a live suspension, whose state was then lost, or replace the end of a live stop.
A suspension that still waits for the machine host, which serves one caller at a time, is not an end yet.
The record stays active until the host has turned to the call (`SuspendRequest::begin`, [ADR 0034](0034-per-sandbox-state-and-suspension.md)), so a restart in that wait leaves the sandbox running.
A sandbox that had been resized may then be left at its starting memory until its owner resizes it again, because the size it had was known only to the request the restart cut off.
As first built the record was written before the wait, and the restart ended a sandbox whose guest had not been touched.
A stop or a destroy that ends commands writes its record a moment before it asks for the turn, and one that is met in that moment still counts as cut off.
The journal line of such an end is an `expire` with the reason `timeout`, unless the owner's own destroy ended it.
As first built the recovery left such a record alone, on the reading that a second destroy conflicts with the first.
That had not been true since a destroy may finish an interrupted one: the owner was answered `404`, no sweep looked at the record, and a machine whose release had not reached its host ran on, uncounted, until its idle limit.

### When a held sandbox ends

A call that holds a sandbox delays only its idle timeout.
A hard deadline or a suspended tenant ends the sandbox under the call.
Such a call is an inspect, a file transfer, a terminal or a tunnel.
It holds the sandbox until the call itself has ended, also when its client went away first; before, the hold ended with the request, and a sandbox could be ended as idle under a write still running in it.

A command is not such a call.
It has the sandbox's one lifecycle slot, a destroy cannot run beside it, and the reaper does not claim a sandbox under a command.
A command that started before the hard deadline therefore runs to its own end.
No command and no held call starts on a sandbox whose hard deadline has passed, and such a call receives `404`.
A timeout extension, a restore of such a sandbox and a fork onto it receive the same `404`, so a deadline that has passed is not moved and the sandbox does not come back.
The restore and the fork are refused before the backend is asked and before a rate-limit token is spent.
The first sweep after the command ends destroys the sandbox.
The owner's destroy is still accepted after the deadline.
Inside the runner that refusal is `Unavailable::Overdue`, kept apart from a sandbox that is not there so that a restore and a fork do not take the path for a lost record; every route answers the two alike.

Nothing starts on a sandbox a destroy has claimed, whether the destroy is a caller's or the reaper's, and nothing extends it.
The reaper claims an expired sandbox when it has a place to end it in, a few at a time ([ADR 0115](0115-platform-only-host-routes-and-admission-refusals.md)), and its destroy can still wait for the sandbox's turn.
An idle sandbox that waits for a place is not claimed yet, so a call sent to it is served and keeps it.
As first built every expired sandbox of a sweep was claimed at once and they were destroyed one after another, so an idle one could answer busy for as long as the ones before it took.
As first built, a claimed sandbox accepted a timeout extension and any held call in that time, answered it as served, and was then destroyed.
A restore of a claimed sandbox and a fork onto it, which is a fork sent again with the `operation_id` that made it, went on to the backend.
The held calls here are an inspect, a file call, a terminal call, a read or change of its resources, a pause, a resume, a stop, a checkpoint, an egress call and a tunnel.
A command, a held call, a timeout extension, a restore, a fork onto the sandbox and another destroy now receive the retryable `409 SANDBOX_BUSY` with `retry_after_ms` 200, and tunnel traffic no longer restarts the idle timer.
It is not `404`, because a destroy that fails gives the sandbox back, and its idle timer then starts again.
Past the hard deadline the answer is the `404` above, claimed or not, except to a destroy.
Calls that already held the sandbox when it was claimed are not told; they end with it.
Inside the runner the claim is its own phase, `Phase::Ending`, kept apart from the phase of a sandbox under a command, which accepts held calls and an extension as before.

## Consequences

- An inspect, a file call, a terminal call, a resources call, a pause, a resume, a stop, a checkpoint, an egress call, a tunnel, a timeout extension, a restore of the sandbox and a fork onto it, sent while the sandbox is claimed by a destroy and its hard deadline has not passed, receive the retryable `409 SANDBOX_BUSY`, where they were served or failed in the backend.
  Sent again after the destroy they receive `404`, the restore and the fork for the ten minutes the runner remembers the sandbox.
- A fork from a claimed source is not refused for the claim, because it holds only its destination.
- A scoped key that relied on reaching another project's sandboxes now receives `404`, including on fork and restore; deleting such a checkpoint receives `404 CHECKPOINT_NOT_FOUND`.
- Listings made with a scoped key leave those sandboxes out.
- A sandbox created with no project and placed in no scope entry answers to every key of its tenant that is not limited to projects, and to the key that created it.
- A sandbox recovered without an entry has no recorded creating key either, so it answers to the keys that are not limited to projects and to no scoped key, the one that created it included.
- On the first restart into this build no sandbox has an entry, so every running sandbox is recovered with no project and no creating key, and until it ends only the keys of its tenant that are not limited to projects reach it.
- `cap_pending` defaults to false when an entry does not state it.
- An operator who clears the journal directory also clears the lifetimes and projects.
- A long download or terminal can now be cut off at the sandbox's hard deadline.
- A long command is not cut off at the hard deadline; the sandbox outlives its deadline by at most the rest of that one command and one sweep interval.
- An owner who wants a sandbox to outlive a long command must extend its timeout before the deadline passes; afterwards the extension receives `404`.
- A restore of a recorded sandbox past its hard deadline, and a fork whose destination is one, receive `404` where they received a retryable `409 SANDBOX_BUSY`.
- Ledger writes are still synchronous file writes on the calling thread; they no longer hold the registry's lock.

## Upgrade and rollback

- The first start of this build finds no entries, as stated above.
- A runner built before this change neither reads nor writes the ledger.
  After a rollback every sandbox gets a fresh default lifetime at the next restart, the tenant cap is not applied to it, and project scope is not enforced after creation.
- Entries written before a rollback stay in the journal directory.
  A later start of this build reads them again: an entry of a sandbox that ended meanwhile is removed, and an entry of one that still runs is applied as it was written, without any timeout change the older build made.
- The operating rule: clear `lifetimes/` in the journal directory before starting this build again after a rollback, and expect the sandboxes then running to be recovered with no project and with the tenant cap owed.

## Evidence

The author of the change reported these runs, on a Linux container with no `/dev/kvm` and against a fake facade.

- The targeted runner library tests passed, including `a_scoped_key_reaches_only_the_sandboxes_of_its_projects` and `a_scoped_key_cannot_fork_restore_or_uncheckpoint_another_projects_sandbox`.
  The second failed when the restore check was removed.
- The registry tests for recovery, the pending cap, pruning and the hard deadline passed.
- Seven integration tests of the runner passed, two of them over HTTP/3.

The authors of the later changes reported these tests as passing against the same fake.

- `a_restore_or_a_fork_waits_for_the_recovery_and_a_refused_one_costs_no_ledger_entry` and `the_idle_timer_starts_when_the_machine_is_up` cover the restore and the fork beside a recovery and the idle timer.
- `a_restore_of_a_sandbox_with_no_entry_is_on_record_while_it_is_under_way` covers the entry written before the launch.
- `nothing_starts_on_a_sandbox_past_its_hard_deadline_but_its_destroy` and `an_overdue_sandbox_is_not_found_to_extend_restore_and_fork` cover the passed deadline.
  The second also covers a restore of a claimed sandbox and a fork onto one, before the deadline.
- `a_prune_keeps_the_entries_a_recovery_says_are_still_owed` covers the kept entries at the registry only; the fake cannot list an unreadable record.
- `a_destroy_cut_by_a_restart_is_finished_by_the_next_sweeps` covers a destroy a restart cut off, one whose turn is not free at the first sweep included.
- `a_sandbox_somebody_is_still_ending_is_left_to_them` covers one that is not cut off.
- `a_wall_clock_set_between_two_starts_moves_no_deadline_on_the_same_boot` covers the entry's `written`, with clocks stated by the test.
- `an_entry_too_long_to_read_back_is_not_written` covers the refused write and the removal of the earlier entry.
- `a_recovery_does_not_adopt_a_sandbox_this_process_created_and_gave_up` and `a_lifetime_too_long_to_count_is_one_that_never_ends` cover the last two rules.

- `a_scoped_keys_fork_waits_for_the_recovery_and_is_then_in_its_sources_project` covers a scoped key's fork during the recovery and its project afterwards.

- `nothing_starts_on_or_extends_a_sandbox_a_destroy_has_claimed` covers an extension, a file write and a destroy sent to a sandbox claimed by the reaper and by a caller's destroy, and the extension after the claim is given back.

No test covers the ledger being written outside the registry's lock, and the rollback rule above was read from the code and not exercised.
The author of this record did not rerun them.
Nothing was run on KVM, and no restart of a runner holding real machines was exercised.
The full test suite was not run for this record.
