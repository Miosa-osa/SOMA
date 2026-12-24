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

### A launch is settled by the record of that launch

`Engine::launch_settlement(instance, launch)` reads what became of one launch, named by its operation identity, from the Instance's durable record, and answers a `LaunchSettlement`.

- `NoRecord`: the store holds no record of the Instance.
- `Ran`: the record's machine was launched by `launch`, whether it still runs or has ended, or was stopped and has another launch over it.
- `NeverRan`: the record holds the intent of `launch` and either ended from the launch with its cleanup complete, or was left launching and the engine's own backend reports its host absent.
- `Unsettled`: anything else, which includes a record of any other launch of the same Instance.

A resume from a Suspension that died before it could answer is settled from this.
`Ran` destroys the Suspension, `NoRecord` and `NeverRan` leave it whole for the next resume, and `Unsettled` keeps it and answers every other resume as busy.
The same resume sent again, with the same operation and Instance, is not settled this way: the engine replays or finishes it.

As first built in this round, the method took the Instance alone and answered `Ran` for every record whose machine had run under any launch.
It was changed before any release carried it.

## Limits

These are stated, not fixed.

- The bound holds only on a store that overrides `StateStore::turn_within`.
  The method's default waits for the turn without a bound.
  The file store and the in-memory store override it.
- A bounded wait in the file store asks for the lock every 5 milliseconds and does not queue.
  A caller that waits without a bound, such as a command, may be served first every time, so a bounded stop behind a steady stream of commands can give up although the turn was free in between.
  A destroy, or a stop that ends commands, is what ends such an Instance.
- A backend whose machine answers one caller at a time cannot release the machine under a running command.
  The hosted KVM machine host is one: there a destroy waits behind the command for as long as the backend waits for a release, then fails, and is sent again.
  `crates/soma/src/engine/managed_termination/claim.rs` states this.
- A record keeps one launch.
  Once the record of a launch has been released, or replaced by a later launch that did not stop it first, `launch_settlement` answers `NoRecord` or `Unsettled` for it, and nothing tells whether it ran.
  A Suspension whose resume ran, crashed before it marked the Suspension as spent, and whose Instance was then destroyed and released before the next start settles as whole.
- A Suspension that settles as `Unsettled` because its Instance's record is of another launch stays busy until that record is released.
  Nothing times that out.

## Upgrade and rollback

Two rules of the engine read "this caller holds the Instance turn" as proof that an earlier process is gone.
A stop or a destroy that finds a record left `Terminating` by another operation runs that cleanup again under its own operation, and one that finds a record left `Executing` asks the backend to release the machine.

- A build from before terminations took the Instance turn ends an Instance without holding it.
  While such a process is still ending an Instance, a process of this build can win the turn, conclude that the other died, and run the same cleanup beside it.
- The settlement of an interrupted resume reads a mark that only this build writes, so a resume an older process is running has no mark and is not seen as in flight.
- The operating rule: stop every older process that uses a state root, the CLI, the MCP server and the API service alike, and wait for its requests to end, before a process of this build is started on that root, and the same in the other direction for a rollback.
- The record format is unchanged by this decision, so nothing needs migrating once the older processes are gone.

Two builds on one state root at the same time were not tested.

## Consequences

- A caller of a bounded engine must treat `StateStore(Conflict)` from a stop, a suspension or a destroy as "in use, send again".
  The store reports a record another request changed first as the same conflict.
- The loopback API answers it as `429 turn_busy`, and the runner answers its destroy as `409 SANDBOX_BUSY`, as ADR 0079 records.
- A destroy that keeps checkpoints interrupts a running command.
- A backend outside this repository that refuses command contexts must override `delivers_command_context`.
- An interrupted resume over an identity that another launch has since used keeps its Suspension instead of destroying it.

## Evidence

Tests named here drive public interfaces with an in-memory store and a test backend, or a route double.
`a_failed_launch_over_a_stopped_record_is_not_read_as_having_run`, `a_launch_left_launching_over_a_stopped_record_is_settled_by_its_host_alone` and `a_record_of_another_launch_does_not_settle_this_one` pin the settlement, and failed against the first form of the method.
`a_destroy_that_gave_up_waiting_is_answered_busy_and_finished_by_its_repeat` pins the runner's answer and failed before the change.
`an_ending_the_facade_gave_up_waiting_for_is_answered_turn_busy` covers the stop, suspension and destroy routes.
The author of this decision did not rerun the tests of the bounded wait, of `ending_commands`, of `delivers_command_context` or of the foreign backend, which the round that added them reported as passing.
Nothing was run on KVM, and no resume was interrupted on a real host.
