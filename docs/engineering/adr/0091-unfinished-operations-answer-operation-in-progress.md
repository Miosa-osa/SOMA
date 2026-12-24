# 0091 - An unfinished operation answers `operation_in_progress`

Status: Proposed

## Context

The engine keeps one durable record for each Instance, and a record can be between two states.
It is `Launching` from the moment a create is admitted until the machine is ready, `Executing` while a command runs, and `Terminating` while a stop or a destroy runs.
An operation that cannot proceed against such a record returns `ManagedStateError::RecoveryRequired`.
An inspection and a command return it for `Launching` and `Terminating`, a graceful stop returns it for `Launching`, and a filesystem or terminal call returns it for all three.
A create returns it when the cleanup of an earlier interrupted launch of the same Instance could not be completed.
A create also returns it when a launch of the same Instance under the same request is still in flight in another caller: the launch holds the Instance's turn from its admission to its answer, and a repeat that cannot take the turn rolls nothing back.
A create, a resume or a fork returns it over the record of a suspension whose release the backend still does not confirm when the launch asks for it again (ADR 0105).
A create or a restore returns it as well when the turn is held and the store has no record of the Instance, because a launch takes the turn before it writes its record.
A command, a filesystem call and a terminal call wait for the turn behind a running command and never behind a launch: they read the record before they ask for the turn and again every 100 milliseconds while they wait, and return it as soon as the record says `Launching`.
That holds for a bounded terminal call too, which is answered this way during a launch and not with the store's `Conflict`.
A call that arrived before the launch wrote its record is answered at the next read, about 100 milliseconds later at worst.
On a store that keeps the default `StateStore::turn_within` only the first read applies, and such a call then waits for the launch.
A graceful stop returns it for a record a dead process left `Launching`; behind a launch that is still running it waits for the turn as a destroy does.
The one record left `Launching` that a graceful stop does not answer this way is a start over a stopped record that a destroy, or a stop that ends commands, had claimed: it rolls that start back and answers with the earlier stop (ADR 0105).

A create or a restore that finds the turn held by a command, a filesystem call, a terminal call or a termination is answered from the record and without the turn (`launch_turn` in `crates/soma/src/engine/managed_launch/turn.rs`).
It writes nothing and releases nothing.
An exact repeat of the launch that produced the active machine is replayed.
A create of an identity whose machine is active answers `MachineAlreadyExists`, and a restore over one answers `OperationConflict`.
Neither looks for a lost machine there, so a machine whose host is gone is reclaimed only by a create that gets the turn.
A create that gets the turn reclaims such a machine whether its record says it was idle or running a command.
As first built it reclaimed only an idle one, and a machine lost during a command, which an inspection reported as stopped and lost, refused every create with `OperationConflict` until a stop, a destroy or a command had ended its record.
A same-request create that arrives after a launch recorded its failure and before it let go of the turn answers `ReplayUnavailable` with the recorded receipt.
The record of an Instance that has ended, and an imported recovery, are no answer by themselves: whoever holds the turn over one is reading it, replacing it, or asking the backend for a release that is still owed.
The launch waits for that holder, asking for the turn again every 20 milliseconds for at most 2 seconds, and returns `RecoveryRequired` when the turn is still held after that.
An earlier revision of this decision answered `OperationConflict` from such a record at once, which refused a start that met a command being refused by a stopped Instance.
Every other record answers `OperationConflict`.
A restore of an Instance the store has no record of answers `MachineNotFound` only when it got the turn.

`soma-api` reported `RecoveryRequired` as `409 state_conflict` with `retryable` false, which is also what it reports for a sandbox that is stopped, already exists, or was asked for an operation its state forbids.
A caller could not tell a sandbox that is still being launched from one whose state is settled.

The MIOSA control plane reads back a create whose answer it did not receive with `GET /v1/sandboxes/{instance}`.
A launch may take up to 180 seconds and the control plane waits 30.
It read `409 state_conflict` on that inspection as a launch that had ended, released the host slot and the volume, and the launch then completed.
The result was a running machine that nothing tracked, on a volume the control plane considered free.

## Decision

`soma-api` reports `ManagedStateError::RecoveryRequired` as `409 operation_in_progress` with `retryable` true, on every loopback `/v1` route that can return it, to a request that states `soma-api-version` 1.18 or later.
A request that states an earlier version, or no version, is answered `409 state_conflict` with `retryable` false, as before this decision.
The other state refusals keep `409 state_conflict` with `retryable` false for every caller.

The code states that the record is between two states.
It does not state that a process is still working on it.
A record left `Launching` or `Terminating` by a process that died answers the same code, and an inspection never repairs it.
A destroy recovers such a record: it waits for the Instance's turn, rolls back a launch that never finished, and finishes a teardown that was interrupted.
A launch that is still running holds that turn, so a destroy sent during it waits, or gives up with the store's `Conflict` where the engine bounds the wait, and is sent again.
It never rolls back a machine the backend has not finished building.
A destroy that gives up marks the launch's record first, so the launch itself releases the machine it built instead of publishing it (ADR 0105).
A caller therefore asks again until its own deadline, and at that deadline destroys the sandbox instead of treating it as absent.

No type in the `soma` crate changes.
The CLI and the MCP server keep `state_conflict` for this condition, because neither has a caller that reconciles a launch through them.

## Compatibility

The status stays 409 for every caller.
A service that serves an API minor below 1.18 refuses a request that states 1.18 with `400 api_version_unsupported` before any route runs, as it refuses any version it does not serve.
A caller that states 1.18 for this code therefore reads `GET /v1/version` first, or treats that `400` as a host that does not know the code and sends the request again stating the minor the host answered with.
An earlier revision of this decision did not say so.
A caller that matches on the code `state_conflict` keeps matching an unfinished operation, because it does not state 1.18: the code and `retryable` change only for a request that states 1.18 or later.
An earlier revision of this decision sent the new code to every caller and filed it as an addition.
It was not one: it took an existing condition away from a code that existing callers match on.

`crate::handle` reads the stated version from the request it is serving and holds it for that request on the thread that serves it (`failure::Answering`), and the translation of a failure reads it there.
A failure translated outside a request, as for the runner's log lines and the details of its destroy answer, keeps `state_conflict`.
The public runner forwards its `filesystem` and `terminal` calls to `crate::handle` with no stated version, so the runner's own callers keep `409 state_conflict` too.
The runner's surface is versioned by the runner protocol and not by `soma-api-version`, so its callers have no way to say that they know the new code.

The cost is that the caller this decision was made for is protected only once it states 1.18.
A control plane that sends no `soma-api-version`, or an earlier one, still reads `409 state_conflict` on an inspection of a launching sandbox, and still cannot tell it from a launch that ended.

## Consequences

- A caller that reconciles a launch must state `soma-api-version: 1.18` or later on the requests it reconciles with.
- A caller must treat `operation_in_progress` as "ask again", and only `404 machine_not_found` as absence.
- A caller that gives up on a launch must send `DELETE /v1/sandboxes/{instance}` before it releases anything the launch may hold.
  While the launch is still running that `DELETE` waits, and on `soma-api` is answered `429 turn_busy` after 30 seconds, or the retryable `500 state_store_failure` when the request does not state 1.18, so the caller sends it again until it is answered as a destroy or as `404 machine_not_found`.
- A create repeated while its own launch is still running no longer replaces that launch: it is answered as in progress and the caller asks again.
- A create over the record of an ended Instance waits up to 2 seconds for whatever holds the turn, and is then answered as in progress.
- A caller that states 1.18 must handle `400 api_version_unsupported` from a host that serves an earlier minor.
- The limitation recorded in `README-pending-decisions.md` under "Tell a running command from an abandoned one" applies here too: the code cannot say whether the operation is alive.

## Evidence

`an_unfinished_operation_has_its_own_retryable_code_from_the_version_that_added_it` in `crates/soma-api/src/failure/logging_tests.rs` pins both codes and which stated version reads which.
`a_sandbox_between_two_states_is_named_as_the_callers_api_version_names_it` in `crates/soma-api/tests/between_states.rs` drives an inspection through `handle` with no version, with 1.17 and with 1.18.
`a_destroy_still_waiting_when_a_launch_ends_releases_the_machine_it_built` in `crates/soma/tests/durable_lifecycle/destroy_behind_launch.rs` holds a launch at a gate in the test backend, keeps a destroy without a bound waiting for the turn, and checks that the destroy is still waiting and nothing was cleaned before the launch is let go.
The test it replaces only had a destroy that had already given up before the launch ended.
`a_create_over_an_ended_instance_waits_for_a_call_that_is_only_reading_its_record` in the same file pins the wait over an ended Instance.
`a_command_a_file_call_and_a_terminal_call_do_not_wait_behind_a_launch` and `a_create_of_an_identity_whose_turn_is_held_with_no_record_is_asked_again` in `crates/soma/tests/durable_lifecycle/launch_turn.rs` pin the answers given without the turn.
They use the in-memory store and a test backend.
The `soma-api` and `soma-local` suites were not run against the launch that holds the turn by the author of that change, who checked by reading that no caller outside the engine takes the turn.
Nothing was run on KVM.
