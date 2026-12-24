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
- A suspension that fails leaves a sandbox's autosize range as its owner has it by then, where it used to stay removed ([ADR 0108](0108-local-suspension-custody-sealed-checkpoints-and-the-docker-contract.md)).

`LocalRuntime::suspension_tenant`, which [ADR 0108](0108-local-suspension-custody-sealed-checkpoints-and-the-docker-contract.md) records, is what the listener asks.

### A destroy releases the sandbox's volume

`DELETE /v1/sandboxes/{instance}` detaches the volume the sandbox ran with, after the sandbox is destroyed, under an identity derived from the destroy's own operation.
A detach that fails is written to the service's log and does not change the destroy's answer.
The volume's owner can still detach or destroy it by name.
A volume that the service has recorded for another tenant, or for none, is left alone unless the platform sent the destroy; a stop follows the same rule and does not name such a volume in its answer ([ADR 0053](0053-durable-data-volume.md)).

### A failed launch or attach keeps an owner that others rely on

A create, a fork, a resume of a Suspension, an attach or an import that fails gives back the identity it had claimed (`give_back` in `crates/soma-api/src/handler/ended.rs`).
Before, an attach or an import that failed did so even when the same tenant had created that sandbox meanwhile, which left a running sandbox with no owner.

- The owner stays while another launch or attach of the same identity is at work in the service.
- It stays while the host has any record of a sandbox of that identity, an ended one included, or a volume of that tenant is bound to it, or while the host does not say.
  A host whose volume root is not on its encrypted mount says that there is no volume, which [ADR 0053](0053-durable-data-volume.md) records as a limit.
  The question about the volume is one more request to `soma-hostd` for each such failure.
- An owner that stays for one of these reasons is given back by the service's sweep once none of them holds ([ADR 0055](0055-release-terminal-machine-records.md)).
  As first built, two of them that overlapped and both failed could leave the tenant on record as the owner of an identity nothing used, for good.

### What a resize answers

`PATCH /v1/sandboxes/{instance}/resources` gains two answers, both `409` and both not retryable.

- `resize_not_applied`: the change applied nothing.
  Its `result` is the report a success carries, which states the reason for each dimension.
- `state_conflict`: the request states an `operation_id` that the last answered attempt of the sandbox used for another request.

A change that states an `operation_id` and repeats the last answered attempt is answered from that attempt and does not reach the machine.
Only the latest answered attempt of a sandbox is kept, in the memory of the running service, and an attempt that could not be answered is not kept.
While a change that states an `operation_id` is being applied to a sandbox, another that states one, the same or not, is answered the retryable `429 sandbox_busy` and does not reach the machine.
It is not made to wait, because it would hold a worker for as long as the machine's host takes to answer and, when that attempt fails, ask the host itself.
An earlier revision of this decision made it wait.

A resize to the total a machine holds is `unchanged` only when that is also what its guest was last asked for.
A grow sent while a larger one is unfinished keeps the jail's `memory.max` at what the larger one needs until the device holds the smaller request, and lowers it afterwards.
Before, the limit went down first, while the guest could still plug memory for the larger one.
When the limit cannot be lowered afterwards, the applied answer states `memory_limit_not_lowered`, as a shrink's does.
A machine that is still moving towards another total, such as one whose grow ended partial, is asked for the new one and answers `applied` or `partial`.
Before, it answered `unchanged` while the guest went on towards the earlier total.
What a guest driver does after a partial change was not observed on KVM.

### Autosize on a stopped sandbox

For a stopped sandbox the host still holds, `GET /v1/sandboxes/{instance}/autosize` answers `200` with the kept range, and `PUT` with `{"enabled":false}` answers `200` and removes it.
`PUT` with a range answers `409 sandbox_not_running`, because a range is checked and defaulted against the running machine.
A sandbox the host does not hold is still `404 machine_not_found`, and one that could not be reached is still `503 resize_unavailable`.

## Compatibility

`resize_not_applied` and `sandbox_not_running` are new error codes on existing routes.
They were added in the round that made the API minor 1.18, and `docs/product/reference/api-surface.md` describes them.
The narrowing of who may resume or discard a Suspension is a narrowing under that document's compatibility rule, made within major 1 for the same reason as the gates of [ADR 0115](0115-platform-only-host-routes-and-admission-refusals.md): the listener is reached only through a trusted caller that states the tenant.
The surface digest covers routes and request fields and not error codes, so it is unchanged by them.
The `429 sandbox_busy` to a keyed change sent beside another is sent whatever version the request states: it is a retryable refusal the route's admission already used, where the request waited before.
The refusals of a volume attach and of the other volume routes that ADR 0053 records use codes those routes already answered, and are not gated either.

## Consequences

- A caller that resumed a Suspension under a tenant other than the one it was sealed for now receives the answer for an unknown Suspension.
- A Suspension the platform took before this change was sealed for the platform tenant and answers to the platform only.
- A caller that detached a volume after destroying its sandbox finds it already detached.
- A caller that treated every `2xx` from a resize as applied was already wrong for a refused change, and now receives `409`.
- A replay of a resize after the service restarted is applied again, and an apply to the same target reports `unchanged` once the guest has reached it.

## Evidence

The authors of the changes reported these tests as passing against a route double.

- `a_suspension_is_absent_to_another_tenant_and_its_resume_belongs_to_its_own` covers the tenancy.
- `destroying_a_sandbox_with_a_volume_releases_the_volume` covers the detach.
- `the_total_a_machine_passes_through_is_asked_for_and_not_reported_as_unchanged` covers a resize sent while the machine moves towards another total.
- `a_smaller_grow_never_lowers_the_limit_below_the_larger_one_it_replaces` covers the order of the limit and the request, against a scripted device.
- `a_stopped_sandboxs_range_can_be_read_and_turned_off_but_not_set` and `a_suspension_that_gave_up_waiting_gives_the_range_back` cover autosize.
- `what_the_owner_sets_while_a_suspension_waits_is_not_undone_by_its_refusal` covers a range and a size set while a suspension is at work, and `a_second_suspension_is_refused_before_the_host_is_asked_while_one_is_at_work` a second suspension.

`a_repeat_of_an_attempt_in_flight_is_refused_at_once_and_applied_once_that_has_ended` in `crates/soma-api/tests/resources_in_flight.rs` covers a keyed change sent beside another.
`an_attach_in_flight_authorizes_nothing_until_the_host_accepts_it` and `ending_a_sandbox_leaves_a_volume_that_is_not_the_callers_alone` in `crates/soma-api/tests/volume_claim.rs` cover the ownership of a volume.
`a_failure_beside_a_create_of_the_same_sandbox_keeps_its_owner` in the same file covers an attach and a create that fail while another create of the same identity is at work.
`a_failed_attach_keeps_the_owner_another_attached_volume_relies_on` in the same file covers an attach that fails beside another attach for the same identity, or after one: the identity keeps its owner while a volume of that tenant is bound to it, or while the host does not say.

No test was found for the two `409` answers of a resize.
The author of this record did not rerun the tests.
Nothing was run on KVM.
