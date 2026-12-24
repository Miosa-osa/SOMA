# 0111 - Suspension tenancy, volume release on destroy, and resize answers on the loopback listener

Status: Proposed

## Context

The loopback listener changed four answers while defects were fixed, and no record said so.

- A Suspension was resumed or discarded for any tenant that knew its identity, and was sealed for the tenant that asked for the suspension even when that was the platform acting on another tenant's sandbox.
- A destroy left the volume of its sandbox attached, although the record that named the volume's owner went with the sandbox, so nobody else would release it.
- A resize that applied nothing answered as a success, and a resize sent twice was applied twice.
- Autosize answered `404 machine_not_found` for a stopped sandbox the host still held, so its range could be neither read nor turned off.

## Decision

### A Suspension answers to its tenant

`crates/soma-api/src/handler/suspension.rs` holds the rule.

- A Suspension is sealed for the tenant that owns the sandbox, also when the platform asks for the suspension.
- A resume or a discard by another tenant is answered as a Suspension that does not exist.
- The platform may resume or discard any Suspension, and the resumed sandbox belongs to the Suspension's tenant.
- A suspension that fails gives a sandbox's autosize range back, where it used to stay removed.

`LocalRuntime::suspension_tenant`, which [ADR 0108](0108-local-suspension-custody-sealed-checkpoints-and-the-docker-contract.md) records, is what the listener asks.

### A destroy releases the sandbox's volume

`DELETE /v1/sandboxes/{instance}` detaches the volume the sandbox ran with, after the sandbox is destroyed, under an identity derived from the destroy's own operation.
A detach that fails is written to the service's log and does not change the destroy's answer.
The volume's owner can still detach or destroy it by name.

### What a resize answers

`PATCH /v1/sandboxes/{instance}/resources` gains two answers, both `409` and both not retryable.

- `resize_not_applied`: the change applied nothing.
  Its `result` is the report a success carries, which states the reason for each dimension.
- `state_conflict`: the request states an `operation_id` that the last answered attempt of the sandbox used for another request.

A change that states an `operation_id` and repeats the last answered attempt is answered from that attempt and does not reach the machine.
Only the latest answered attempt of a sandbox is kept, in the memory of the running service, and an attempt that could not be answered is not kept.

### Autosize on a stopped sandbox

For a stopped sandbox the host still holds, `GET /v1/sandboxes/{instance}/autosize` answers `200` with the kept range, and `PUT` with `{"enabled":false}` answers `200` and removes it.
`PUT` with a range answers `409 sandbox_not_running`, because a range is checked and defaulted against the running machine.
A sandbox the host does not hold is still `404 machine_not_found`, and one that could not be reached is still `503 resize_unavailable`.

## Compatibility

`resize_not_applied` and `sandbox_not_running` are new error codes on existing routes.
They were added in the round that made the API minor 1.16, and `docs/product/reference/api-surface.md` describes them.
The narrowing of who may resume or discard a Suspension is a narrowing under that document's compatibility rule, made within major 1 for the same reason as the gates of [ADR 0079](0079-platform-only-host-routes-and-admission-refusals.md): the listener is reached only through a trusted caller that states the tenant.
The surface digest covers routes and request fields and not error codes, so it is unchanged by them.

## Consequences

- A caller that resumed a Suspension under a tenant other than the one it was sealed for now receives the answer for an unknown Suspension.
- A Suspension the platform took before this change was sealed for the platform tenant and answers to the platform only.
- A caller that detached a volume after destroying its sandbox finds it already detached.
- A caller that treated every `2xx` from a resize as applied was already wrong for a refused change, and now receives `409`.
- A replay of a resize after the service restarted is applied again, and an apply to the same target reports `unchanged`.

## Evidence

The authors of the changes reported these tests as passing against a route double.

- `a_suspension_is_absent_to_another_tenant_and_its_resume_belongs_to_its_own` covers the tenancy.
- `destroying_a_sandbox_with_a_volume_releases_the_volume` covers the detach.
- `a_stopped_sandboxs_range_can_be_read_and_turned_off_but_not_set` and `a_suspension_that_gave_up_waiting_gives_the_range_back` cover autosize.

No test was found for the two resize answers.
The author of this record did not rerun the tests.
Nothing was run on KVM.
