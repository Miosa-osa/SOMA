# 0111 - Suspension tenancy, volume release on destroy, and resize answers on the loopback listener

Status: Proposed

## Context

The loopback listener changed four answers while defects were fixed, and no record said so.

- A Suspension was resumed or discarded for any tenant that knew its identity, and was sealed for the tenant that asked for the suspension even when that was the platform acting on another tenant's sandbox.
- A destroy left the volume of its sandbox attached, although the record that named the volume's owner went with the sandbox, so nobody else would release it.
- A resize that applied nothing answered as a success, and a resize sent twice was applied twice.
- Autosize answered `404 machine_not_found` for a stopped sandbox the host still held, so its range could be neither read nor turned off.

An independent review later found that automatic sizing had no record of its own and did not do what its code said.

- It grew memory only after use had risen by 256 MiB, which a guest that has already touched nearly all it has cannot show, so such a guest was never grown.
- One thread asked every sandbox's machine host in turn, so one that ran a long command or hung held up all the others.
- Every reading counted as use of the sandbox, so an abandoned one with a range never reached the idle ceiling.
- It took the time between two readings from the host's date, and a maximum that is no whole number of memory blocks was refused by the device each time it was asked for.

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

### The history after automatic sizing is turned off

`PUT` with `{"enabled":false}` removes the range and keeps the history of changes, which its answer and every later `GET` still carry.
Before, the history went with the range, so a caller could not learn of a change made since it last read, although the sandbox keeps the size that change gave it.
A change that was already on its way to the machine is added to the history when it is made.
One that was decided and not sent is dropped.
The history stays readable because an answer can be lost: the caller sends the same request again, or reads, and misses nothing.
It ends when a range is set again, when the sandbox is destroyed or suspended, and when the service restarts, because it is held in memory.
It also ends one hour after the newest change in it, so that a sandbox that ended by itself does not hold it for good.
`policy`, `usage` and `problem` are `null` while sizing is off, as before.

### How automatic sizing reads and changes a sandbox

`crates/soma-api/src/autosize` holds the rules.

- Each sandbox is read by a thread of its own, every two seconds, and one whose last reading is not finished is left out, so a busy or hung machine host holds up only its own sandbox.
  One that is found not running is left out for the next 15 rounds, so it is sized again within about 30 seconds of its next start.
- Use is read from the process that holds the machine, in `/proc`, and from nowhere else.
  The fallback that read the guest's own counters through a file operation is removed: it waited behind commands and counted as use.
  A sandbox whose process the service cannot see is not sized, and `problem` says that its usage could not be read.
- The machine host is asked for the size at the first reading, after a `PATCH .../resources` or a suspension of the same service, and otherwise about every 30 seconds.
  From the moment such a change is sent, the size stated before it is dropped and nothing is decided until the host has stated the size again.
  That holds for a suspension when it begins and again when it ends, also when it is refused before the next reading.
  `usage` is `null` until then, because it would name the size from before.
  A change automatic sizing made itself is in the limit and the total of `usage` as soon as it is in `history`, where they named the old size until the next reading before.
  A change decided before that moment is dropped if it has not been sent to the host yet.
  One that was sent just before a `PATCH` and reaches the host just after it still replaces what the owner set, because the host serves callers in the order they reach it and cannot tell which was decided first.
  An earlier revision of this record said that automatic sizing never does so.
  A size that is only 30 seconds old stays in use while the host is busy.
- The machine host answers one caller at a time, so a sandbox is not resized while it runs a command.
  A change that is due waits up to 10 seconds for the host and is decided again at the next reading, so it is usually made when that command ends.
  A guest that needs more memory within one long command than it has when the command begins is not helped.
  The rise in its memory is measured from the first reading of that command, also when changes were refused meanwhile, so the growth is still made when it ends.
  Work left running in the background by a command that returned is no command, and the sandbox is resized while it runs.
- Neither a reading of a sandbox's size, by `GET .../resources` and `GET .../autosize` too, nor a change made by automatic sizing counts as use of the sandbox.
  A `PATCH .../resources` still does.
  A sandbox that nobody uses therefore ends at the 30 minute idle ceiling although it has a range, unless it was created with `keep_alive` ([ADR 0079](0079-keep-alive-and-jailed-host-liveness.md)).
  A machine host started by an earlier build counts them as before until the sandbox is launched again.
- Memory that rises is grown as before.
  A guest with less than 256 MiB untouched shows no rise, so it is grown by a quarter, and by 512 MiB at least, while it keeps half a processor busy or 35 percent of a smaller limit.
  A guest that does not touch the added memory has room again and is not grown further, and one that plugs none of it is asked again after two minutes.
  The same measure of a guest at work now decides when idle memory is taken back.
- A range that ends between two of the device's 2 MiB blocks, or past what the machine has, is served up to the last whole block, and is shown as its owner set it.

The host sees which memory a guest touched and not what it needs.
A guest that goes on reading new files fills added memory with page cache and may be grown to its maximum.

`LocalRuntime::automatic_resizer` in `soma-local` gives the service a `Resizer`, which holds none of the runtime, so a waiting request occupies no worker of the service.

## Compatibility

`resize_not_applied` and `sandbox_not_running` are new error codes on existing routes.
They were added in the round that made the API minor 1.18, and `docs/product/reference/api-surface.md` describes them.
The narrowing of who may resume or discard a Suspension is a narrowing under that document's compatibility rule, made within major 1 for the same reason as the gates of [ADR 0115](0115-platform-only-host-routes-and-admission-refusals.md): the listener is reached only through a trusted caller that states the tenant.
A `history` that is not empty while `enabled` is `false` adds no field and is sent whatever version the request states, because the field was always a list of the changes made.
That automatic sizing no longer keeps an unused sandbox alive changes no route, field or code, and holds for every API version, because the idle ceiling was always documented and `keep_alive` is the way past it.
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

`a_hung_sandbox_holds_up_no_other_and_a_busy_one_is_changed_once_it_is_free` in `crates/soma-api/tests/autosize_controller.rs` covers the readings beside a busy, a hung and a stopped host, against scripted machines.
`turning_sizing_off_keeps_the_changes_it_made_until_it_is_turned_on_again` and `a_change_still_on_its_way_when_sizing_is_turned_off_is_in_the_history` in `crates/soma-api/tests/autosize_history.rs` cover the history after a turn-off, against a scripted machine.
`the_history_of_a_sizing_that_ended_is_dropped_an_hour_after_its_last_change` covers its end.
`the_size_read_right_after_a_change_is_not_the_one_before_it` in the same file covers `usage` beside a change.
`a_guest_that_was_shrunk_until_it_was_full_grows_for_its_next_build`, `a_full_guest_at_work_that_needs_no_more_is_grown_one_step_and_no_further` and `a_range_that_ends_between_two_blocks_is_served_up_to_the_last_whole_one` cover the decision over simulated readings.
`nothing_is_decided_from_a_size_its_owner_changed_while_the_host_is_busy` in `crates/soma-api/tests/autosize_owners_size.rs` covers a `PATCH` before, beside and after what automatic sizing asks and a suspension refused between two readings, `a_change_is_not_asked_for_once_the_size_changed_after_it_was_decided` one between its decision and its request, and `a_rise_in_memory_is_measured_from_the_first_reading_of_a_command_that_refuses_a_change` the rise.
`reading_a_size_and_sizing_by_itself_are_no_use_of_a_machine` covers what counts as use.
`scripts/autosize-proof.sh` puts its loads in the background for the reason above, and was not run after that change.

No test was found for the two `409` answers of a resize.
The author of this record did not rerun the tests.
Nothing was run on KVM.
