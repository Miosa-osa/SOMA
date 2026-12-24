# 0105 - Bounded termination waits, stops that end commands, and launch settlement

Status: Proposed

## Context

[ADR 0079](0079-platform-only-host-routes-and-admission-refusals.md) bounds how long a stop, a suspension or a destroy holds a pooled facade, and records the HTTP answers.
The fixes that made that true added public items to the `soma` and `soma-local` crates, and changed what one backend answer means.
A review found that no decision recorded them, although a public interface and a trust assumption change only with one.

The same round changed how a resume from a Suspension that died before it could answer is settled.
The first form read "an Instance ran" from the phase of the Instance's record alone.
A second review found that a record can be of another launch of the same identity than the one the Suspension was marked for.
A launch over a stopped record that fails puts the stopped record back, and that record tells of the machine stopped earlier.
A Suspension was destroyed on that reading, although no machine had ever run from it.

## Decision

### A termination may be given a bound on its wait for the Instance turn

`Engine::bound_termination_wait(wait)` makes every stop, suspension and destroy of that engine give up once it has waited `wait` for the Instance turn.
One that gives up fails with `ManagedFailure::StateStore(StateStoreFailureKind::Conflict)` and may be sent again.
`LocalRuntime::bound_termination_wait` sets the same bound on the runtime's engine.
An engine that is never given a bound waits as before.

A stop or a suspension that gave up changed nothing.
A destroy, and a stop that ends commands, had already recorded that the Instance is ending, so no new command starts, and the same or a later request finishes it.

### A stop may end a running command

`StopMachineRequest::ending_commands()` asks for a stop that does not wait for a command the Instance is running.
It claims the record without the turn, as a destroy does, and is recorded as a stop.
`LocalRuntime::destroy_machine` uses it for an Instance with published checkpoints, which it stops and keeps.
Such a destroy therefore releases the machine under a running command, exactly as a destroy of an Instance without checkpoints does.
Before, it waited for the command.

### A backend says whether it delivers a command's context

`Backend::delivers_command_context` is a new trait method whose default answers `true`.
A backend that answers `false` refuses a command that carries an environment, a working directory, a user or standard input as `BackendFailureKind::Unsupported` before it addresses the machine, and the engine keeps the sandbox.
From a backend that answers `true`, `Unsupported` to a command means the machine can no longer be served, and the engine releases the sandbox.

This changes the meaning of `Unsupported` for every backend written outside this repository.
One that refuses contexts and keeps the default now loses its sandbox to the first such command.
It must override the method to answer `false`.

### A record left executing is recovered only by the backend that holds its machine

A destroy, or a stop that ends commands, that finds a record left executing asks the backend to release the machine.
When the record names another backend kind than the engine's own, the engine answers `StateStoreFailureKind::Corrupt` and leaves the record as it was.
Before, the other backend was asked to release a machine it never had, and its answer ended the record.

The same check now covers three more records (`never_launched.rs` and `admission.rs` in `crates/soma/src/engine/managed_termination`).
A destroy of a record left launching rolls back what the launch built, so it is refused the same way to an engine of another backend kind than the launch intent names.
As built before, that destroy went ahead: a backend that owns nothing of the Instance answered that it owned nothing, the answer read as a finished rollback, and a machine that still ran was recorded as destroyed.
A destroy of a record whose launch failed is refused the same way, although nothing is asked of any backend for it, because an engine never ends a record of a backend it is not.
A termination sent again under its own operation identity against a record left `Terminating` is refused the same way, where the cleanup used to be asked of the wrong backend.
In each case the record is left as it was for the backend it names.

### A launch holds the Instance turn

A launch, a restore, a fork and a workspace start take the Instance turn before they are admitted and hold it until they answer.
Before, a launch held no turn: a destroy that read the record between the launch's first write and the backend's answer rolled back a machine that was not built yet, recorded the Instance as destroyed, and left the machine the backend then built running under no record.
A destroy, a stop or a suspension sent during a launch now waits for the turn, or gives up with the store's `Conflict` on an engine with a bound, and a destroy that gets the turn after the launch published releases the machine the launch built.
A termination that finds a record left launching while it holds the turn therefore knows the process that launched it is gone, as it knows of a record left executing.
A launch never waits for the turn: it asks once with a wait of zero and, when the turn is held, answers from the record without writing or releasing anything.
[ADR 0091](0091-unfinished-operations-answer-operation-in-progress.md) lists those answers and what a command, a filesystem call and a terminal call are answered during a launch.
The cleanup of a launch whose publishing write fails is unchanged: the record stays launching, and the same launch sent again or a destroy rolls it back.

### A launch is settled by the record of that launch

`Engine::launch_settlement(instance, launch)` reads what became of one launch, named by its operation identity, from the Instance's durable record, and answers a `LaunchSettlement`.

- `NoRecord`: the store holds no record of the Instance.
- `Ran`: the record's machine was launched by `launch`, whether it still runs or has ended, or was stopped and has another launch over it.
- `NeverRan`: the record holds the intent of `launch` and ended from that launch's own failure with its cleanup complete, and the launch that failed was not admitted over an earlier attempt of itself.
- `Unsettled`: anything else, which includes a record of any other launch of the same Instance, a record left launching, a record of that launch that a destroy ended, whether it was launching or had failed, and the failure of a launch that was sent again over an attempt whose outcome was never recorded.

A record left launching answers `Unsettled` whatever the backend says of its host.
The record is written before the backend is asked for a machine and published after it answered, so a launch whose publishing write failed, or whose process died after the backend answered, leaves the same record over a machine that ran.
As first built, a record left launching whose host the backend reported absent answered `NeverRan`, and a Suspension whose resume had run could be resumed a second time.
The same launch sent again over a record left launching rolls back whatever the first attempt left, which may be a machine that ran.
As built in the round after, a repeat that then failed recorded the launch's own failure with its cleanup complete and answered `NeverRan`, and a repeat refused for want of a prepared machine released the record and answered `NoRecord`, so the same Suspension could again be resumed a second time.
A launch is now admitted with a mark when the record it replaces or rolls back already tells of the same launch operation without saying it never ran: a record left launching, a machine that operation launched, a destroy of either, or a failure that carries the mark.
A marked launch that fails records the mark on its failed record, `relaunched`, and that record answers `Unsettled`.
A marked launch refused for want of a prepared machine leaves its record launching instead of releasing it, which is the one exception to the release ADR 0102 describes: the same operation is still admitted again, and a different operation is refused until the record is destroyed.
The mark is a field older builds do not know, and they refuse a record that carries it as corrupt.
Only the same resume sent again and producing a machine settles such a launch, as `Ran`, which spends the Suspension.
A destroy of the Instance followed by the release of its record still answers `NoRecord`: the engine keeps nothing of a released record.
The local runtime therefore does not read `NoRecord` as a launch that never ran, as the next section records.

A resume from a Suspension that died before it could answer is settled from this.
`Ran` destroys the Suspension, `NeverRan` leaves it whole for the next resume, and `Unsettled` and `NoRecord` keep it and answer every other resume as busy.
The same resume sent again, with the same operation and Instance, is not refused as busy: the engine replays or finishes it.

`NoRecord` under a mark is not a launch that never ran.
The mark is written before the launch and cleared when the launch itself reports that it left nothing, so a mark that is still there belongs to a launch nobody saw the end of.
Its record may never have been written, or the launch ran, was left launching by a publishing write that failed, was destroyed, and had its record released, and nothing tells those apart.
As built in the two rounds before, `NoRecord` left the Suspension whole, and the left-launching-then-destroyed-then-released sequence let the same memory and secrets resume a second time as another Instance.
`settled` in `crates/soma-local/src/runtime/suspension/here.rs` is where this is decided.

The same resume sent again over a mark that does not settle is admitted, as before, and may launch again from the same members under the same Instance identity.
Before it launches, the mark is noted as `unsure`, durably.
A repeat that is admitted over no record and then fails leaves a record that answers `NeverRan` of the repeat, and the note is what keeps that from being read as an answer about the attempt before it.
An `unsure` mark is settled only by `Ran`.
The failure of a repeat no longer clears the mark either, unless the record already said `NeverRan` of the earlier attempt before the repeat began.

A Suspension kept this way ends in one of three ways: the same resume is sent again and produces a machine, the Suspension is destroyed by its owner, or it expires and the sweep removes it.

As first built in this round, the method took the Instance alone and answered `Ran` for every record whose machine had run under any launch.
It was changed before any release carried it.

## Limits

These are stated, not fixed.

- The bound holds only on a store that overrides `StateStore::turn_within`.
  The method's default waits for the turn without a bound.
  The file store and the in-memory store override it.
  A launch asks for the turn once through the same method and never waits for it, so on a store that keeps the default a create waits behind whatever holds the Instance.
- A bounded wait in the file store asks for the lock every 5 milliseconds and does not queue.
  A caller that waits without a bound, such as a command, may be served first every time, so a bounded stop behind a steady stream of commands can give up although the turn was free in between.
  A destroy, or a stop that ends commands, is what ends such an Instance.
- A backend whose machine answers one caller at a time cannot release the machine under a running command.
  The hosted KVM machine host is one: there a destroy waits behind the command for as long as the backend waits for a release, then fails, and is sent again.
  `crates/soma/src/engine/managed_termination/claim.rs` states this.
- A record keeps one launch.
  Once the record of a launch has been released, or replaced by a later launch that did not stop it first, `launch_settlement` answers `NoRecord` or `Unsettled` for it, and nothing tells whether it ran.
  A Suspension whose resume ran without marking it as spent, because the process crashed or the launch's publishing write failed, and whose Instance was then destroyed and released, is therefore kept and busy, not whole.
  The cost is the other case the engine cannot tell from it: a resume that crashed after writing its mark and before its launch was admitted leaves a Suspension that is whole and still answers every other resume as busy.
  The same resume sent again, a destroy of the Suspension, or its expiry ends that.
- A launch the backend answered and the engine then refused, because the answer did not match what was asked, is recorded as that launch's own failure once its cleanup is complete, and settles as `NeverRan` although a guest may have run before the cleanup.
  The record has no field that tells it from a launch the backend refused.
- A Suspension is not protected from the same resume sent again.
  A repeat over a record left launching rolls that machine back and launches again, and a repeat after the record was released launches again, in both cases from the same members and under the same Instance identity.
- A Suspension that settles as `Unsettled` because its Instance's record is of another launch stays busy until that record is released.
  Nothing times that out.

## Upgrade and rollback

Two rules of the engine read "this caller holds the Instance turn" as proof that an earlier process is gone.
A stop or a destroy that finds a record left `Terminating` by another operation runs that cleanup again under its own operation, and one that finds a record left `Executing` asks the backend to release the machine.

- A build from before terminations took the Instance turn ends an Instance without holding it.
  While such a process is still ending an Instance, a process of this build can win the turn, conclude that the other died, and run the same cleanup beside it.
- The settlement of an interrupted resume reads a mark that only this build writes, so a resume an older process is running has no mark and is not seen as in flight.
- The operating rule: stop every older process that uses a state root, the CLI, the MCP server and the API service alike, and wait for its requests to end, before a process of this build is started on that root, and the same in the other direction for a rollback.
- A build from before a launch took the Instance turn launches without holding it, so beside a process of this build it reopens the race between a launch and a destroy that this decision closes.
- The record of a failed launch may carry a new optional member, `relaunched`, in its launch basis, written only when it is true.
  A record without the mark is byte for byte what earlier builds wrote, and this build reads every earlier record.
  A build from before the mark refuses a record that carries it as corrupt, because the record refuses unknown fields.
  After a rollback such an Instance cannot be inspected, launched over or destroyed by the older build; it is destroyed with this build before the rollback, or its record is removed by the operator.
- The Suspension claim file may carry a new `unsure` line after the mark.
  A build from before it ignores the line, so after a rollback it settles such a mark as that build did, which can leave a Suspension whole that this build would keep busy.
- Nothing else in the record format changes, so nothing needs migrating once the older processes are gone.

Two builds on one state root at the same time were not tested.

## Consequences

- A caller of a bounded engine must treat `StateStore(Conflict)` from a stop, a suspension or a destroy as "in use, send again".
  The store reports a record another request changed first as the same conflict.
- The loopback API answers it as `429 turn_busy`, and the runner answers its destroy as `409 SANDBOX_BUSY`, as ADR 0079 records.
- A destroy that keeps checkpoints interrupts a running command.
- A backend outside this repository that refuses command contexts must override `delivers_command_context`.
- A destroy, a stop or a suspension sent during a launch waits for the launch, where a destroy used to roll it back at once.
- A create on a store that keeps the default `StateStore::turn_within` waits behind whatever holds the Instance turn.
- A sandbox whose launch was left unfinished, or failed, is destroyed only through the backend that launched it; through another backend the destroy fails as a corrupt store and the record stays.
- An interrupted resume over an identity that another launch has since used keeps its Suspension instead of destroying it.
- An interrupted resume whose Instance has no record keeps its Suspension busy to every other resume, where it used to leave it whole.
  A caller that gets `ResourceConflict` for a resume with a new operation or Instance sends the interrupted resume again with its own operation and Instance, or destroys the Suspension.
- A failed repeat of a resume no longer frees the Suspension for another resume unless the earlier attempt's own record said it never ran.

## Evidence

Tests named here drive public interfaces with an in-memory store and a test backend, or a route double.
`a_failed_launch_over_a_stopped_record_is_not_read_as_having_run`, `a_launch_left_launching_is_not_read_as_never_ran_once_its_host_is_gone` and `a_record_of_another_launch_does_not_settle_this_one` pin the settlement, and failed against the first form of the method.
`a_destroy_over_a_launch_left_launching_does_not_settle_it_as_never_ran` pins the destroyed record.
`a_destroy_during_a_launch_waits_for_it_and_releases_the_machine_it_built`, `a_destroy_of_a_launch_left_launching_is_refused_to_another_backend`, `a_destroy_of_a_launch_that_failed_is_refused_to_another_backend` and `a_repeat_of_a_destroy_left_unfinished_is_refused_to_another_backend` in `crates/soma/tests/durable_lifecycle/launching.rs` pin the turn a launch holds and the backend check.
`a_repeat_that_fails_over_an_attempt_that_ran_does_not_settle_the_launch_as_never_ran` and `a_repeat_refused_for_want_of_a_prepared_machine_keeps_the_record_of_an_attempt_that_ran` pin the mark.
`a_launch_left_launching_then_destroyed_then_released_never_reads_as_a_whole_suspension` and `a_repeat_that_failed_over_an_unsettled_attempt_does_not_settle_the_attempt_before_it` in `crates/soma-local/src/runtime/suspension/here/tests.rs` pin what the local runtime makes of each settlement, and `a_mark_remembers_that_its_resume_was_sent_again_over_an_unsettled_attempt` in `crates/soma-local/src/suspension/tests.rs` pins that the note outlives its writer.
They drive the function `resume_here` and `recover` decide by, not a resume: no test here launches a machine from a Suspension.
`a_destroy_that_gave_up_waiting_is_answered_busy_and_finished_by_its_repeat` pins the runner's answer and failed before the change.
`an_ending_the_facade_gave_up_waiting_for_is_answered_turn_busy` covers the stop, suspension and destroy routes.
The author of this decision did not rerun the tests of the bounded wait, of `ending_commands`, of `delivers_command_context` or of the foreign backend, which the round that added them reported as passing.
Nothing was run on KVM, and no resume was interrupted on a real host.
