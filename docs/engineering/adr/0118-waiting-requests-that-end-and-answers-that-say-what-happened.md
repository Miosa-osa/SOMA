# 0118 - Waiting requests that end, and answers that say what happened

Status: Proposed

The project owner chose the direction of every decision in this record on 2026-12-29.

## Context

Commands, filesystem calls and terminal calls wait for one turn at their sandbox.
[ADR 0115](0115-platform-only-host-routes-and-admission-refusals.md) gave up a waiting filesystem call whose caller has gone away, and left commands out, because the client of a command may leave on purpose and the runner keeps the result of one for the journal.

A client with a time limit reported such a command as unanswered while it still waited behind a long one.
It ran all the same once the long one had ended, so a person or a program that sent it again had it run twice.

## A command nobody waits for is not started

This replaces the sentence of ADR 0115 that excepted commands.

A command that still waits for its sandbox when its caller has closed the connection is given up and never runs.
A command that was sent to the machine is not touched: it runs to its end, and the runner journals it with its exit code as before.

- The engine asks about ten times a second while the command waits for the Instance turn, and the client of the KVM machine host does while it waits for that host.
  Both use the `soma::FileCaller` that filesystem calls use, through `ExecuteMachineRequest::asked_by` and `ExecutionRequest::caller`.
  The type keeps its name, because it is public and says the same of both.
- The command ends as `MachineBusy`, which already means a command that did nothing.
  Nothing is recorded for its operation, so the same operation can be sent again and then runs once.
- The caller is also asked after the engine had to learn from the machine how an earlier command ended ([ADR 0117](0117-a-machine-outlives-the-process-that-ran-its-command.md)).
- On the loopback listener the caller is the connection.
  A client that ended only its sending side cannot be told from one that left, so it is taken for gone, but only while its command waits.
- On the runner the caller is the request, for `exec` and for the command of a create, and the reader of the events for `exec/stream`.
  A command given up there is journaled with status 429 and no exit code.
- A command that is served at once is never asked about, so a client that sends a command and leaves without waiting still has it run when the sandbox is free.
  One that wants a command to run whatever becomes of its connection keeps the connection until the command has started, which `exec/stream` shows with its first output.
- A caller that leaves in the moment its command is sent does not stop it.

Terminal calls are not given up this way.
A command through the command line ends with its process while it waits, and one through the MCP server is not given up when its client cancels it.

No API version is needed for this: the only caller whose answer changes is one that is not there to read it.

### Alternatives considered

- **Answer a command that has waited too long.**
  A command has no bound on its wait that suits every caller, and a caller that has one states it by leaving.
- **Stop a command that has started when its caller leaves.**
  Its effects may be half done, and callers leave long commands on purpose.

### Consequences

- A caller that timed out behind a busy sandbox may send its command again without having it run twice, unless the first one had started.
- A client that sent a command to a busy sandbox and left on purpose, counting on it to run later, must now wait for it to start.

### Evidence

- `crates/soma/tests/durable_lifecycle/left_command.rs` covers the engine: the waiting command never runs, the started one runs to its end, and the same operation then runs once.
- `a_command_whose_caller_goes_away_before_its_turn_is_never_sent` in `crates/soma-local` covers the machine host's client, buffered and streamed, against a socket that accepts nobody.
- `crates/soma-api/tests/caller_left.rs` covers the loopback listener on a real socket, and `crates/soma-api/tests/runner/command_left.rs` covers `exec` and `exec/stream` over HTTP/2, both with a facade in place of KVM.

Each fails when the caller is not handed on; the one for the machine host then waits longer than its test may take.
Nothing was run on KVM, and no test covers the command of a create, or HTTP/3.

## A file call that waits too long is answered busy

A filesystem call waited behind a command for as long as the command ran.
A client that waits 30 seconds, which many HTTP clients do, gave up on it and could not tell whether a write had been made.

A filesystem call now waits 25 seconds for its sandbox and is then given up: nothing was sent, and the answer says so and that the call may be sent again.
25 seconds is short of the usual limit of a client by enough for the answer to arrive, and by the second a request may wait for a worker.

- The wait is one deadline over the Instance turn and the turn at the machine host.
  `soma::FileCaller::waiting_at_most` takes a caller for gone once the time has passed, so the engine and the machine host's client need nothing new.
- On the loopback listener the answer is the `429 turn_busy` that a machine that could not take a request already answers.
  Only a request that states API 1.19 or later has the bound.
  An earlier version, or none, waits as it did, because a client written for it may count on that.
- The public runner has no version of this API to state, so all of its file calls have the bound.
  They answer the `429 SANDBOX_BUSY` that a sandbox with too many calls already answers, and a forwarded `filesystem` call answers `429 turn_busy`.
- Most runner calls are several guest operations.
  The bound is on the first one that has to be served, so that a call refused as busy did nothing; a call that has begun goes on, and is given up when its client leaves.
  An append counts its wait for the sandbox's other appends in its 25 seconds.
  An upload has the bound at each transfer, because it fills a temporary file that is removed when it is given up, and keeps its shorter one of 15 seconds while its body arrives.
- Commands and terminal calls have no such bound: a command is dropped when its caller leaves, and a terminal call states `turn_wait_ms`.
- The command line and the MCP server wait as before.

### Consequences

- A client of the runner whose file call waited longer than 25 seconds behind a command is now refused with a retryable answer it already had to handle, and must send it again.
- A client that tries again at once may wait another 25 seconds, and holds a worker while it does, within the share of its sandbox.
- After a restart of the service during a command, the first call to that sandbox still waits up to two minutes for the machine host to say that the command is over (ADR 0117), whatever version it states.
- A runner call that is caught between two of its guest operations by another caller's command can still wait longer than 25 seconds.

### Evidence

- `a_file_call_that_waited_as_long_as_it_may_is_answered_busy_and_never_sent` in `crates/soma/tests/durable_lifecycle/left_command.rs` covers the engine.
- `crates/soma-api/tests/file_busy.rs` covers the answer and the time for a request that states 1.19, and that 1.18 and no version wait on.
- `a_file_call_behind_a_long_command_is_told_to_retry_and_did_nothing` in `crates/soma-api/tests/runner/command_left.rs` covers an upload, a write, a download and a forwarded write on the runner over HTTP/2.

All of them use fakes in place of a machine; nothing was run on KVM.

## A resume sent again names the sandbox the first one started

A resume spends its Suspension.
A caller that lost the answer and sent the same request again was told `404 suspension_not_found`, while the sandbox it had started ran and was billed.
When the host had chosen the sandbox's identity, the caller had no name for it.

The same resume, sent again under its own `operation_id`, now returns the sandbox the first one started.

- Before a spent Suspension is destroyed, the host writes one small file in its suspension store, named by the Suspension.
  It holds the operation, the Instance and the tenant, and nothing of the sandbox's state.
  A resume that a crash cut short after its machine ran leaves the same file when it is settled.
- A file is kept for 24 hours, and at most 1024 are; the oldest goes for a newer one.
  Neither is a setting: a repeat comes within minutes, and the files together stay below a few hundred kilobytes.
- The answer is given from the Instance's own record, and only while that says that the machine of this very resume runs.
  Once the sandbox has ended there is none to return, and the repeat reads `404` as before.
- The tenant kept in the file is compared first.
  Another tenant, another operation and a request that names another sandbox read the same `404`, word for word, as when nothing was ever there.
- While the Suspension is still there, a repeat that names no sandbox takes up the identity its first attempt was launching, instead of drawing another that is refused beside it.
- The file is a hint and never custody.
  One that cannot be written or read back costs a repeat its answer, and never keeps a Suspension or starts a second sandbox.
- Only a request that states API 1.19 or later is answered so.

### Consequences

- A repeat reaches its answer only on the host that held the Suspension.
- Resumes that spent their Suspension before this version left no file, and their repeats answer `404`.

### Evidence

- `a_spent_suspension_still_names_the_sandbox_its_resume_started` in `crates/soma-local` covers a finished and an interrupted resume with a real suspension store and the engine's test backend.
- `what_is_remembered_of_spent_suspensions_is_bounded_and_ages_out` in `crates/soma-local` covers both bounds.
- `crates/soma-api/tests/resume_repeat.rs` covers the answer, the four cases that still read `404`, and the repeat that takes up a launch.

Nothing was run on KVM.

## An attach says how large the volume is

The owner of a volume may name a larger class than the volume has, because a control plane that claims a volume back after a reboot does not know its size.
The volume keeps its size, and the answer did not say so.
A caller that recorded what it had asked for learned of the difference only later, when a detach and attach on the running sandbox was refused for the size.

The answer to an attach now carries `size_class_gib`, the size of the volume as the host has it.

- The frame `soma-hostd` answers an attach with has a fixed length and no room for the size.
  A longer one would be unreadable to a service that is not restarted together with the daemon.
  The service therefore reads the volume with the request that already exists, while it still holds the volume against any other change, and nothing on the daemon's socket changes.
- A read that fails does not undo the attach.
  The answer then leaves the field out rather than repeating what was asked.
- `GET /v1/volumes/{volume}` carries the field too, for a caller that lost the answer.
- Both carry it only to a request that states API 1.19 or later.

### Evidence

- `an_attach_says_how_large_the_volume_is_and_not_what_was_asked` in `crates/soma-api/tests/volume_size.rs` covers the answer with a facade in place of the daemon.
- `the_owner_claims_its_volume_back_with_a_larger_class_and_can_start` in `crates/soma-hostd` already covers that the volume keeps its size.

Nothing was run against a running daemon.

## A suspension says that writes were lost

A guest writes out its files before it acknowledges a suspension.
When the host's disk refused some of those writes, most often because it was full, the sandbox was still answered as suspended, and only the host's log said that something was missing.

The answer to a suspension now carries `writes_lost`.
The suspension itself succeeds as before: a guest that has acknowledged it cannot be given back, so refusing at that point would destroy the sandbox.

- The host counts what its disk refused, and the guest is not asked.
  The flush the guest agent makes, `sync`, returns nothing, and the acknowledgement has no field for it.
  A guest kernel's write to its own disk can only fail because the host refused it, so the host's count misses none, and it needs no new guest.
- The count covers the machine's whole run and not only the last flush.
  A page whose write failed earlier is as absent from the Suspension's disk as one that failed at the end.
- The process that holds the machine writes a note beside the staged members when the count is not zero, as it does for the CPU.
  Its answer on the machine host's socket does not change, so a service and a machine host of different builds still understand each other.
  A machine host started by an earlier build writes none, and its sandbox reads as having lost nothing.
- The record kept beside the Suspension holds it, so the same suspension sent again answers the same.
  The field is left out of that record when nothing was lost, because an earlier build refuses a record with a field it does not know.
- Only a request that states API 1.19 or later is told.

### Consequences

- The answer says that something is missing and not what: neither the host nor the guest knows which files the refused blocks belonged to.
- After a rollback to an earlier build, a Suspension that lost writes is kept and cannot be resumed until this build is back.
- A checkpoint and a stop do not say it.
  A stop already reports itself as not graceful when the durable volume lost writes.

### Evidence

- `a_suspension_says_that_the_sandbox_lost_writes_also_when_it_is_answered_again` in `crates/soma-local` covers the note, the sealed record, the repeat and the resume with a real suspension store.
- `crates/soma-api/tests/suspend_lost_writes.rs` covers the answer.
- The count itself is covered by the block device's own tests in `crates/soma-kvm`.

No test covers the step from the count to the note, because reading a machine needs KVM, and nothing was run on KVM.
