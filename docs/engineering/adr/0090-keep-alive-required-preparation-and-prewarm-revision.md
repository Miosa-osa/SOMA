# 0090 - Keep-alive, required preparation and a prewarm revision

Status: Proposed

## Context

[ADR 0079](0079-keep-alive-and-jailed-host-liveness.md) decides `keep_alive` on a create, which API 1.15 shipped, and that a host ends when its jailed worker dies.
This decision was made beside it on another branch and is reduced here to what it adds: what a shutdown request means to a kept machine, how a host is told of a dead worker, `require_prepared`, and the prewarm revision.

Three gaps in the loopback API made a control plane guess, and each guess could lose a machine or a setting.

A machine host ends a machine nobody has addressed for 30 minutes, so that a client that died between create and destroy does not leak one.
A control plane that runs always-on machines sent `keep_alive` on create, and every build before API 1.15 refused the field as unknown.
The caller then created the machine without it and kept it alive by reading it every ten minutes, so a control-plane outage longer than the ceiling ended machines whose records still said running.

A create is served by a prepared machine when the host has one for the shape, and restores a machine on demand when it has none.
A caller that accepts only a prepared machine learned which it got from the receipt of a `201`.
It then failed the sandbox on its own side while the machine it had rejected stayed on the host with no owner.

`PUT /v1/prewarm` replaces the whole desired set, and a writer builds its replacement from an earlier `GET /v1/prewarm`.
Two writers that read the same set each wrote it back with their own change, and the second silently removed what the first had added.
Each saw its own readback, so neither could tell.

## Decision

`POST /v1/sandboxes` accepts `require_prepared` beside the `keep_alive` of ADR 0079, both optional booleans that are `false` when absent.

`keep_alive` asks the host not to end the machine for idleness.
The machine host starts no idle watch for it, and a shutdown request on its socket is answered by carrying on.
The machine ends when its caller stops or destroys it, when its guest ends, or when its jailed worker or its host process dies.

ADR 0079 has the watcher of a jailed worker send the idle shutdown when the worker ends without its guest having ended it.
A shutdown request ends only a host that is idle by then, so on that message a host whose worker had crashed stayed, holding its socket name and reading as live, and one asked to stay never ended.
The watcher therefore sends a message of its own, `worker_ended`, whatever the machine was launched with.
It is the one message for every end nobody here asked for: a worker that died, a guest that shut down and a guest that restarted.
It does not say which, because the loop reads that from its own worker, or from its own process for a machine that is not in a jail, and does nothing while that machine runs.
A message that reaches the host of another machine under the same name therefore ends, restarts and marks nothing.
As first built a guest's own end was a message `guest_ended` that said how and was believed, so the watcher of a displaced host could release or restart a healthy machine.
This build refuses that line, which hosts of earlier builds still send, as a call it does not know.
The loop answers `worker_ended` by starting the machine again after a restart, as below, and otherwise by releasing what is left and ending.
The watcher repeats the message, a second apart, until the loop has dealt with the end or the host's name is gone.
As first built it connected once, so a host out of descriptors at that moment kept a machine that had ended, and one whose guest had restarted refused every request until it was destroyed.
An inspection that finds the machine gone ends the host too, and this host releases the machine first and gives up its name last.
It then closes the connection without an answer, which the caller reads as an unavailable machine, and the caller's next look finds no host.
A host whose network lease the broker did not confirm released keeps its name and stays to ask again (ADR 0096), so there the caller is told of a failure and not yet of a lost machine.

A jailed worker ends with its machine.
A command, file, terminal, pause, resume, memory, workspace or checkpoint exchange whose outcome is not certain ends the guest there.
The worker answers that failure and then exits with status 10, so the watcher ends its host and the sandbox reads as lost.
Status 10 names no end of the guest, so the machine is not started again.

A command that certainly started no process is refused instead, and the machine stays Ready.
There are three such refusals: the worker cannot build a guest command from the request, the guest's agent is too old for an argument and was sent nothing ([ADR 0051](0051-guest-api-level-and-ranged-files.md)), or the agent answered that it would not start the command ([ADR 0106](0106-a-command-ends-when-its-group-lets-go-of-its-output.md)).
As first built the worker ended the machine for all three.
Every other failure of a command ends it: an exchange that broke off or timed out, a reply that is not the command's, an agent that failed after its spawn, and a refusal that follows output, which contradicts itself.
The other exchanges need no such rule, because what a guest or a device refuses there is an answer and not a failure:

- A file operation the guest cannot be sent, or that the guest refuses, is answered as refused; only a broken exchange fails.
- A terminal call is checked against the protocol's bounds before a worker is asked, and the guest's refusal is an answer; only a broken exchange fails.
- A memory request fails only when the worker's own machine thread gives no answer, since the device's refusal is an answer.
- A workspace change fails when the exchange broke, when the machine could not be paused or resumed for it, or when a refused change could not be rolled back; a refusal that was rolled back is an answer.
- A pause or a resume fails only when it could not be confirmed.
- A checkpoint the worker refuses leaves the machine, and only one after which the source cannot be shown to run ends it.

The refusal of a command is the guest's own word, and a hostile guest can send it after it started something.
It gains nothing outside its sandbox: a process left behind is what any detached process already is, the exchange has ended so no later answer is taken for this one, and the caller who is told that nothing ran is told so about its own command by its own guest.
A caller that does not trust its workload must not take the answer as proof.

A guest that ends its machine under an operation is told apart from a lost machine.
The worker sends no request to a guest that has already ended the machine.
It answers the failure and exits with status 8 or 9, so a reboot is started again in place as below and a shutdown reads as one.
It exits the same way after a checkpoint whose pause met the guest's end.
An operation that failed is different, because an agent whose session broke resets its own machine, and that reset looks like a restart.
After such a failure the worker exits with status 8 only when the agent printed its power-off line, and with status 9 only when the machine reset and the agent had said on the console that a restart was asked for inside the guest.
Every other reset after a failure is a lost machine, status 10, and is not started again.
That includes the reset of an agent that says neither, of a guest kernel that crashed, of a program that called `reboot` itself instead of asking the agent, and of a shutdown cut short before its line.
A guest can print the line without a restart, which gains it a restart of its own machine that it can have by asking.
A reset with no operation in progress is taken for a restart whatever caused it, as before.
As first built it exited with status 10 in both cases, and the end was noticed only when no request arrived in the 250 ms between two looks.
The operation itself still fails, and a failed command makes the engine release the sandbox, so a command that reboots its own guest ends that sandbox and not only its machine.
A request to stop or destroy a guest that has already ended is answered without asking the guest.

As first built the worker process stayed after its machine was gone, so a host that looked at the process took a dead machine for a running one.
A worker whose launch failed never held a serving machine and is still ended by its host.
The host may now leave just before the release that a failed command asks for is answered, so a caller whose release gets no answer looks again, and completes it as it does when it finds no host.

An inspection therefore ends a machine whose worker is gone, and keeps one whose worker runs and gave no usable answer.
A host stops using a machine after an exchange that timed out or whose reply did not fit, because a late reply would be read as the answer to the next request, and it never uses that machine again.
The guest may still serve its network then, so a read must not end it.
The inspection is refused as unavailable, the sandbox does not read as lost, and a stop or a destroy ends it by force.
Every other request to that machine is refused as unavailable too, and a checkpoint as unconfirmed, except that a close of its egress window is still made.
Before, a pause, a resume, a checkpoint, a resize, a tunnel and an egress change answered that the sandbox was not found, and a command could answer that it was not supported.
An egress close answered as not found also counted as made, while the guest could still have been using the network.
An inspection that comes before a worker that reported a failure has left is refused in the same way, and the next one reads the lost machine.
As first built the inspection could not tell a machine that gave no answer from a dead one and released it.
An inspection of a machine without `keep_alive` starts its 30 minutes again in this case too, so one that is polled stays until its caller ends it.
A machine that is not in a jail is ended by its own process at that moment, so an inspection finds it gone.

A guest that restarts itself ends its machine too, and its host starts the Instance again in place.
That start boots the Generation with a new root disk and never the checkpoint or the suspension the machine came from.
A jailed machine reaches it since its worker is watched until it ends; before that a restart inside a jail started nothing.
A machine launched by a restore, a fork or a resume is therefore not started again: it would answer as ready under the same identity without the disk it was given, and nobody would be told.
Neither is a machine whose workspace volume was detached while it ran ([ADR 0098](0098-volume-destroy-names-its-instance-and-launch-ownership-switch.md)).
The host releases such a machine and ends, and the sandbox reads as lost, whether or not it was asked to stay.
A durable volume keeps its data, and a new restore of the checkpoint or a create starts the sandbox again.
Whether a restart should bring back the disk the machine had is not decided.

Any identified caller may set it, as any identified caller may create a sandbox: the machine still counts against capacity, and its record is still listed, stopped and destroyed like any other.
A caller that sets it owns the machine until it ends it, so it must keep the identity it created.
The field covers the machine that create starts and is not recorded; ADR 0102 says what a restore, a fork and a resume do.

`require_prepared` refuses the create, before a machine is built, unless a prepared machine serves it.
The refusal is `409 prepared_pool_short` with `retryable` true, carried by the new backend failure kind `PreparedPoolShort`.
The host admits the launch only by taking a machine primed for exactly its Generation and boot memory, and never an unprimed spare.
A launch that restores its own machine is refused too: a restore, a resume, a launch with transparent hugepages, and a launch with a volume on a host with no jail.
[ADR 0102](0102-required-preparation-refusals-and-keep-alive-on-relaunch.md) gives that refusal, which no refill clears, its own kind and code.
A machine host that was primed and still answered with an on-demand machine is ended before the create answers.
A `201` to a create that set the field therefore always carries the receipt preparation `prepared_worker`.
A refusal by a pool that was asked is counted as a miss in the prewarm readback, so a planner sees the demand.
The Docker and macOS backends keep no prepared machines and always refuse it, with the kind of ADR 0102.

`GET /v1/prewarm` and the answer to `PUT /v1/prewarm` carry `revision`, a string that names the desired set.
`PUT /v1/prewarm` accepts an optional `if_revision`.
When it is present the set is replaced only while it is still at that revision, and otherwise the answer is `409 revision_mismatch` with `result.revision` holding the current one and nothing changed.
The comparison and the replacement happen under one lock.
A request without `if_revision` replaces the set whatever it is, as before.

The revision is the first 128 bits of a SHA-256 over the set a caller controls: each target's reference, Generation, boot memory and count in a canonical order, the number of unprimed spares, and whether the set was persisted.
It is a digest and not a counter, so the persisted file keeps its format, the revision means the same after a restart, and a set changed and changed back is the set that was read.
What is built or claimed is not covered, so the revision holds still while the pool fills and drains.
A caller treats it as opaque.

## Compatibility

All of it is additive under the rule in `docs/product/reference/api-surface.md`: one optional request field on create, one optional request field and one response field on prewarm, and two new error codes that only a request carrying a new field can receive.
They arrive with API minor 1.18, and a caller that needs one names `1.18` in `soma-api-version`, so an older host refuses with `400 api_version_unsupported` instead of an unknown-field `400`.

`soma::LaunchMachineRequest` and `soma::LaunchRequest` gain `with_require_prepared`, and `soma::BackendFailureKind` gains `PreparedPoolShort`.
The enum is exhaustive, so a backend or surface outside this repository that matches on it must add the arm.
`soma_local::PrewarmStatus` gains `revision`, `soma_local::PrewarmError` gains `RevisionMismatch`, and `soma_local::set_prewarm_targets_if` is new beside `set_prewarm_targets`.

The launch frame between `soma-api` and a machine host carries `keep_alive` only when it is set.
A machine host built before ADR 0079 refuses a frame that carries it, so a machine asked to stay is never held by a host that would reap it.

## Trust

`keep_alive` removes a reaper, so a caller that sets it and forgets the machine leaks it until someone destroys it.
The listener is loopback and reached through a trusted caller, which is the party that already decides which machines exist.
Capacity admission is unchanged, so a leaked machine is visible in `GET /v1/capacity` and `GET /v1/sandboxes`.

## Not decided here

The guest agent ends a session that receives no authenticated request for 24 hours, and that ceiling is compiled into every captured Generation.
`keep_alive` does not change it, so a kept machine still needs one guest request a day, which any command provides.
An inspection is answered by the machine host and does not reach the guest.
What the guest does when that ceiling passes was not established for this decision.
Removing it needs a guest protocol decision and a KVM run.

None of this was exercised on a KVM host.
`a_refused_command_keeps_the_machine_serving` in `crates/soma-vmm/src/tests/pause.rs`, `only_an_invocation_the_agent_refused_outright_is_a_refused_command` in `crates/soma-vmm/src/sandbox/operations_tests/refusals.rs` and `a_command_the_worker_refused_reads_as_the_refusal_and_keeps_the_handle` in `crates/soma-local/src/backend/kvm/jailed/streaming_tests.rs` hold the refusals, over a test platform, a scripted session and a scripted worker.
`a_request_to_a_guest_that_ended_is_not_sent_to_it`, `only_a_restart_asked_for_inside_the_guest_is_its_own_end_after_a_failure` and `a_worker_whose_operation_met_the_guests_own_end_exits_as_the_guest_ended_it` in `crates/soma-vmm`, with `only_a_restart_prints_a_line_the_host_reads_as_one` in `crates/soma-guest-agent`, hold the pieces of the guest's own end; no test here drives a guest that reboots under a request.
The tests cover the request path, the pool claim, the idle decision, the wire frame, the revision and the refusal mapping, on a host without `/dev/kvm`.
`a_host_ends_with_its_dead_worker` and `a_host_asked_to_stay_ends_with_its_dead_worker_too` in `crates/soma-local/src/backend/kvm/host/serve/worker_tests.rs` drive the serve loop and its watcher over a child process that lives and is then killed.
`only_a_machine_that_was_given_no_saved_disk_is_started_again` in the same file holds which machines a guest restart ends.
`a_refused_inspection_of_a_dead_machine_returns_once_its_host_cannot_be_found` in the same file holds the order in which an inspection ends one, and `an_inspection_leaves_a_running_machine_that_stopped_answering` that it ends no running one.
That test also holds what the other requests to such a machine answer.
`only_an_operation_that_ended_a_ready_machine_loses_it` in `crates/soma-vmm/src/tests/pause.rs` holds which failures end a worker, over a test platform; the exit itself needs a machine that reached Ready, so no test here runs it.
`a_cleanup_whose_host_leaves_without_an_answer_finds_nothing_left` in `crates/soma-local/src/backend/kvm/host/tests/liveness.rs` covers a release whose host leaves first.
`the_watcher_says_that_the_machine_ended_until_it_is_heard` in `guest_end.rs` beside it covers a connect that fails and a line that is lost.
