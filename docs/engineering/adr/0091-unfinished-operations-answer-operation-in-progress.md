# 0091 - An unfinished operation answers `operation_in_progress`

Status: Proposed

## Context

The engine keeps one durable record for each Instance, and a record can be between two states.
It is `Launching` from the moment a create is admitted until the machine is ready, `Executing` while a command runs, and `Terminating` while a stop or a destroy runs.
An operation that cannot proceed against such a record returns `ManagedStateError::RecoveryRequired`.
An inspection and a command return it for `Launching` and `Terminating`, a graceful stop returns it for `Launching`, and a filesystem or terminal call returns it for all three.
A create returns it when the cleanup of an earlier interrupted launch of the same Instance could not be completed.

`soma-api` reported `RecoveryRequired` as `409 state_conflict` with `retryable` false, which is also what it reports for a sandbox that is stopped, already exists, or was asked for an operation its state forbids.
A caller could not tell a sandbox that is still being launched from one whose state is settled.

The MIOSA control plane reads back a create whose answer it did not receive with `GET /v1/sandboxes/{instance}`.
A launch may take up to 180 seconds and the control plane waits 30.
It read `409 state_conflict` on that inspection as a launch that had ended, released the host slot and the volume, and the launch then completed.
The result was a running machine that nothing tracked, on a volume the control plane considered free.

## Decision

`soma-api` reports `ManagedStateError::RecoveryRequired` as `409 operation_in_progress` with `retryable` true, on every loopback `/v1` route that can return it.
The other state refusals keep `409 state_conflict` with `retryable` false.

The code states that the record is between two states.
It does not state that a process is still working on it.
A record left `Launching` or `Terminating` by a process that died answers the same code, and an inspection never repairs it.
A destroy recovers such a record: it waits for the Instance's turn, rolls back a launch that never finished, and finishes a teardown that was interrupted.
A caller therefore asks again until its own deadline, and at that deadline destroys the sandbox instead of treating it as absent.

No type in the `soma` crate changes.
The CLI and the MCP server keep `state_conflict` for this condition, because neither has a caller that reconciles a launch through them.

## Compatibility

The status stays 409, so a caller that matches on the status is not affected.
A caller that matches on the code `state_conflict` no longer matches an unfinished operation.
The control plane at the time of this decision then treats the answer as an unexpected response and does not release anything, which is the safe direction.
`retryable` changes from false to true for this condition only.
The compatibility rule in `docs/product/reference/api-surface.md` counts a new error code as an addition, so it arrives with the next API minor.

## Consequences

- A caller must treat `operation_in_progress` as "ask again", and only `404 machine_not_found` as absence.
- A caller that gives up on a launch must send `DELETE /v1/sandboxes/{instance}` before it releases anything the launch may hold.
- The limitation recorded in `README-pending-decisions.md` under "Tell a running command from an abandoned one" applies here too: the code cannot say whether the operation is alive.

## Evidence

`an_unfinished_operation_is_a_retryable_conflict_with_its_own_code` in `crates/soma-api/src/failure/logging_tests.rs` pins both codes.
Nothing was run on KVM.
