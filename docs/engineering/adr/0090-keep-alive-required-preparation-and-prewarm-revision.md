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
  Some file requests are any amount of work, so their exchange has one hour, the longest a command may run, where every other file request has 10 seconds, `FILE_WORK_BUDGET` in `crates/soma-guest/src/control/deadline.rs`.
  A recursive remove is as much work as its tree is large.
  A write, a change of mode and a rename are as much as the file they name is large, when that file is still the image's: a guest's root is an overlay, and the first change of such a file copies all of it before the request is answered.
  Opening it for writing is enough, so a write of no bytes, which the runner's append begins with, copies it too, and a file that is replaced whole is copied before it is emptied.
  The requests one file operation is made of share the hour.
  A write of a secret at launch and the mode a new directory is given have nothing to copy and keep the 10 seconds.
  Each wait around such a request, in the worker, in the process that owns the worker and in the caller of the machine host, is longer by the same hour, so the wait nearest the guest ends first.
  The time is the host's, so guests of every agent build have it, and the sandbox serves nothing else meanwhile, as during a command.
  It is compiled into the worker, so a sandbox held by a worker of an earlier build keeps the 10 seconds until it is launched again.
  A request that takes longer than the hour still ends the machine.
  The price is that a guest that stops answering under a write is noticed after the hour and not after 10 seconds, and the calls that wait for the sandbox wait behind it as behind a command.
  As first built all of them had the 10 seconds, and a large tree or a large file of the image cost the sandbox.
- A remove takes its path without a `/` or `/.` at the end, in the worker and in the guest's agent.
  The kernel follows a link that is named so, and a recursive remove of `link/` emptied the directory the link named and answered `wrong_kind`.
  It now removes the link, as it does for `link`, with an agent of every Generation, because the worker does it before it asks.
  A file named with a `/` at its end is removed too, where it was refused `wrong_kind`.
- The guest's agent removes a tree on a thread with 64 MiB of stack.
  The removal goes one call deeper for each level of the tree, and the agent is the guest's first process, whose own stack is far smaller: a tree tens of thousands of levels deep could end the guest.
  Each level also holds a descriptor, of which the agent allows itself 65,536 before it removes a tree, so a deeper tree is refused as `failed` with nothing below that depth removed.
  An agent of an earlier Generation keeps its own stack until its Generation is built again.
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
A reset alone does not say that anybody asked for it, because an agent whose session broke resets its own machine too.
So the worker exits with status 8 only when the machine reset and the agent had printed its power-off line, and with status 9 only when the agent had said on the console that a restart was asked for inside the guest.
Every other reset, and a triple fault, is a lost machine, status 10, and is not started again, whether an operation was in progress or not.
That includes the reset of an agent that says neither, of a guest kernel that crashed, of a program that called `reboot` itself instead of asking the agent, and of a shutdown cut short before its line.
A guest can print the line without a restart, which gains it a restart of its own machine that it can have by asking.
A console line counts by how it ends, because the agent's text follows whatever another program last wrote there without ending its line, such as a prompt.
As first built the line had to stand alone, so a restart behind such a prompt could read as lost, above all with an older agent, which prints the line once.
The host reads it this way for agents of every Generation, and the agent did not change.
As first built a reset with no operation in progress was taken for a restart whatever caused it, so a kept machine whose agent or kernel had failed came back on an empty root disk and read as running.
The agent prints its line for a restart a second time just before the reset, because the host reads only the last 4096 bytes of the console; an older agent prints it once, about three seconds earlier, and a restart whose line was pushed out by then reads as lost.
As first built the worker exited with status 10 for a reboot and for a shutdown that an operation met, and the end was noticed only when no request arrived in the 250 ms between two looks.
The operation itself still fails, and a failed command makes the engine release the sandbox, so a command that reboots its own guest ends that sandbox and not only its machine.
As first built a triple fault was not an end of the guest at all, so its sandbox read as running until the next request failed.
A virtual processor that cannot go on ends the guest in the same way: an error KVM reports, an exit SOMA does not accept, or an access to a physical address that neither memory nor a device answers, which root inside the guest can make through `/dev/mem`.
It is a lost machine too, also when the guest has other processors that still run, and as first built it was not recorded, so an idle sandbox read as running until the next request.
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
The Instance starts at the CPU count and the memory it had last, so a restart keeps a live resize whose size its caller was answered.
As first built it started at the size it was launched with.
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

## A guest nobody asks anything

An agent built before this change ends its session, and resets its machine, when 24 hours pass without a request from its host.
That limit is compiled into every Generation captured with it, and neither an inspection nor traffic on the sandbox's own ports is such a request.
As first built such a machine lost its processes after a day, and one started by a create was booted again on an empty root disk.

The worker now sends every guest one request of its own every 6 hours, whatever its caller does.
It is the guest API level probe of [ADR 0051](0051-guest-api-level-and-ranged-files.md), an ordinary read that agents of every level answer and that changes nothing in the guest.
It is sent only between two requests of the caller, and is neither journaled nor counted as activity, so the 30 minute idle ceiling and the runner's idle timers are unchanged.
The guest has two minutes to answer it, where most of a caller's file requests have 10 seconds, because nobody waits for the answer and a guest that is only starved or behind a stalled disk must not lose its machine to it.
A guest that stays silent for all of that time, closes its session or stops has failed, and its sandbox reads as lost.
As first built it had the 10 seconds of a caller's request.

One thread answers the owner and sends this request, so a request of the owner can arrive behind it and wait for it, at most two and a half minutes.
Every wait for the answer of a Ready session, in the worker, in the process that owns the worker and in the caller of the machine host, therefore has that time on top of its own.
The times are together in `crates/soma-vmm/src/sandbox/ceiling.rs`, and the outer waits are derived from them.
As first built a memory request waited five seconds and an abort ten, so one sent behind a slow answer gave up a machine whose guest had answered in time.

A paused guest's clock goes on, so an old agent would end itself as soon as it is resumed after a day.
The worker therefore runs a paused machine for this one answer every 6 hours and pauses it again.
Its workload runs for that moment too, normally the time of one exchange and at most two minutes, and the sandbox reads `paused` and refuses commands throughout.
A virtual CPU that does not leave the guest within 15 seconds does not cost the machine: that pause is taken back, the guest runs on, and the worker tries again five seconds later until the guest is paused or its owner resumes it.
As first built the worker used the pause its owner asked for, which then had two seconds and ended the process when they passed.
A suspended sandbox has no machine and no session, and its agent waits without a limit, so nothing is sent.

An agent built from this change on has no such limit: it waits for as long as its machine exists, because the process that holds the session holds the machine, and a session its host gives up is closed.
The worker does not tell the two apart and sends its request to both, because no guest API level says which one answers.
A machine that is held by a machine host and worker of an earlier build is still under the limit until it is launched again, because that worker sends nothing.
After 24 hours without a guest request its agent resets it, that worker reports a restart, and that host boots a machine started by a create again on an empty root disk and lets any other read as lost.
Until it is launched again such a sandbox needs one request a day that reaches its guest, such as a command, and one that is paused for a day ends itself when it is resumed.

## A guest that is slow to flush or to stop

The guest agent flushes its filesystems before it answers a shutdown or a suspension, and an unmount of the workspace flushes that volume.
A guest with enough memory may hold up to 4 GiB that was never written.
As first built the host waited 5 seconds for the first two answers and 10 for the third, and ended the machine when they had passed.

- The host waits 5 minutes for each of them, and for a mount, `FLUSH_BUDGET` in `crates/soma-guest/src/control/deadline.rs`.
  That is 4 GiB at about 14 MiB a second, and it was chosen and not measured.
  The agent starts its own time for the answer when the flush has ended, in agents of every Generation read for this, so older Generations gain the longer wait without a new capture.
- A guest that never answers is therefore given up after 5 minutes, and its machine is then ended as before.
  A stop of such a guest takes that much longer than it did.
- A paused guest is resumed for a stop, and then asked like a running one, so its workload runs again until the guest has answered.
  As first built it was released as it was, and what it had not written to a durable volume was lost although the caller had stopped the sandbox to keep it.
  A guest that cannot be resumed fails the stop and is ended as one that never answers is.
- A stop that ends commands, `StopMachineRequest::ending_commands`, does not ask the guest: its machine is released by force, and what the guest had not written is lost.
  Only a caller of the engine can ask for one; no route of the loopback API or of the runner does.
- A guest whose owner is gone, paused or not, or whose sandbox is destroyed by force outside a jail, still has 5 seconds.
  A forced destroy in a jail does not ask the guest at all.
  The destroy of a sandbox that keeps published checkpoints is recorded as a stop and is released by force like any other (ADR 0105), so neither a caller's `DELETE` nor the runner's reaper waits for a flush.
  Either can lose what the guest had not written to a durable volume, so a caller that wants it kept stops the sandbox first.
- The waits of the session, of the supervisor of a jailed worker and of the caller of the machine host are derived from that time in `crates/soma-vmm/src/sandbox/ceiling.rs`, `crates/soma-local/src/backend/kvm/jailed.rs` and `crates/soma-local/src/backend/kvm/host/mod.rs`.
  The caller of a stop waits about 11 minutes for its answer, of a workspace change about 16 and of a suspension about 21, each once the host has taken the request.
  A workspace change has the time twice, because one that fails half way is undone.
- A machine host of an earlier build keeps the short times, and releases a paused guest without asking it, until its sandbox is launched again, and an older service stops waiting for a stop or a workspace change of a new host after four and a half minutes.

A pause of the owner, and the pause in which the disk of a workspace is exchanged, had 2 seconds, and a virtual CPU that needed longer, behind a page fault of the host for example, ended the worker and the sandbox.

- Both now have 15 seconds and are taken back when they pass, as the worker's own pause is: the guest runs on.
- The 15 seconds are for the device thread as well, which stops before the virtual CPUs are asked to.
  That thread cannot leave a disk request it has begun, and a flush lasts as long as the host's own disk takes.
  A pause it holds up is taken back before any virtual CPU was asked, and what it leaves of the 15 seconds is the virtual CPUs', at least two of them.
  As first built the wait for it had no end, and a flush of more than about three and a half minutes outlasted the wait around the pause and cost the sandbox.
  A checkpoint pauses the same way and is refused the same way.
- The owner is told that the pause was not confirmed, and may ask again.
  The loopback API and the runner answer it `503 pause_unavailable`, retryable, a code both had for a pause that was not confirmed, so nothing depends on the API version a request states.
  `soma_vmm::FailureKind` gains `PauseNotTaken` and `soma_vmm::sandbox::SessionError` gains the same name for it; both are exhaustive.
  An owner that repeats a pause while the worker still owes it one is told `paused`, as the sandbox reads.
- A detach mounts the volume again and is refused, and an attach is refused, and the sandbox keeps the workspace it had.
- Two pauses cannot be taken back, and give the virtual CPUs 60 seconds before they end the machine: the one that takes a disk away again that the guest refused to mount, and the one after a guest acknowledged its suspension, which had 5.
  Their wait for the device thread has no end of its own; the wait around the worker ends it.

## Trust

`keep_alive` removes a reaper, so a caller that sets it and forgets the machine leaks it until someone destroys it.
The listener is loopback and reached through a trusted caller, which is the party that already decides which machines exist.
Capacity admission is unchanged, so a leaked machine is visible in `GET /v1/capacity` and `GET /v1/sandboxes`.

## Not decided here

Whether a restart asked for inside a guest should bring back the root disk it had stays open, as above.

None of this was exercised on a KVM host.
`a_refused_command_keeps_the_machine_serving` in `crates/soma-vmm/src/tests/pause.rs`, `only_an_invocation_the_agent_refused_outright_is_a_refused_command` in `crates/soma-vmm/src/sandbox/operations_tests/refusals.rs` and `a_command_the_worker_refused_reads_as_the_refusal_and_keeps_the_handle` in `crates/soma-local/src/backend/kvm/jailed/streaming_tests.rs` hold the refusals, over a test platform, a scripted session and a scripted worker.
`a_reset_is_what_the_agent_said_was_asked_for_and_otherwise_a_lost_machine` in `crates/soma-kvm/src/x86_64/run.rs` holds which resets are restarts, from console text.
`a_guest_nobody_uses_is_asked_well_within_its_limit_and_before_the_owner` in `crates/soma-vmm/src/sandbox/worker/wait.rs` holds when the worker's own request is due, and `a_guest_nobody_asks_anything_outlives_every_host` in `crates/soma-guest-agent` that a new agent has no limit; no test sends that request to a machine, running or paused.
`every_wait_for_a_ready_session_outlasts_the_workers_own_request` and `a_guest_that_could_not_be_paused_again_stays_the_owners_paused_guest_until_it_is` in `crates/soma-vmm` hold the waits behind that request and the retried pause, the second over a scripted attempt, and `a_probe_with_a_budget_ends_with_it` in `crates/soma-guest` that the exchange has the time it is given.
`only_a_request_that_is_any_amount_of_work_is_given_the_time_it_takes` in `crates/soma-guest` and `everyone_who_waits_for_a_file_operation_of_any_size_outwaits_the_guest` in `crates/soma-vmm` hold the times of the long file requests; none removes a large tree or copies a large file of an image.
`removes_the_link_also_when_its_name_ends_in_a_separator` and `removes_a_tree_deeper_than_the_callers_stack` in `crates/soma-guest-agent` and `a_remove_names_the_entry_itself_to_a_guest_of_any_age` in `crates/soma-vmm` hold what a remove removes, the second with a tree of 15,000 levels on a host.
`a_device_thread_that_cannot_stop_in_time_runs_on` in `crates/soma-kvm` holds a stop of the device thread that is taken back, over a thread that is kept from its devices and no virtual machine.
`a_request_to_a_guest_that_ended_is_not_sent_to_it`, `only_a_restart_asked_for_inside_the_guest_is_its_own_end_after_a_failure` and `a_worker_whose_operation_met_the_guests_own_end_exits_as_the_guest_ended_it` in `crates/soma-vmm`, with `only_a_restart_prints_a_line_the_host_reads_as_one` in `crates/soma-guest-agent`, hold the pieces of the guest's own end; no test here drives a guest that reboots under a request.
`old_guest_refuses_workspace_mounts_without_losing_control` and its sibling in `crates/soma-guest` hold the time an unmount and a shutdown are given, `every_wait_for_a_ready_session_outlasts_the_workers_own_request` that the waits around them are longer, and `a_guest_that_was_slow_to_stop_keeps_serving` in `crates/soma-vmm` and `a_pause_the_worker_took_back_keeps_the_handle_and_one_it_cannot_vouch_for_does_not` in `crates/soma-local` that a pause taken back keeps the machine, over scripted guests and workers.
`a_paused_guest_is_run_again_and_asked_to_leave` in `crates/soma-vmm` holds the stop of a paused guest, over a scripted guest and no virtual machine.
No test flushes a guest with much unwritten data, delays a disk of the host, keeps a virtual CPU from stopping, or exchanges a disk under either.
The tests cover the request path, the pool claim, the idle decision, the wire frame, the revision and the refusal mapping, on a host without `/dev/kvm`.
`a_host_ends_with_its_dead_worker` and `a_host_asked_to_stay_ends_with_its_dead_worker_too` in `crates/soma-local/src/backend/kvm/host/serve/worker_tests.rs` drive the serve loop and its watcher over a child process that lives and is then killed.
`only_a_machine_that_was_given_no_saved_disk_is_started_again` in the same file holds which machines a guest restart ends.
`a_restart_keeps_the_size_of_a_live_resize` in `crates/soma-local/src/backend/kvm/host/serve/restart.rs` holds the size it is started with, and no virtual machine.
`a_refused_inspection_of_a_dead_machine_returns_once_its_host_cannot_be_found` in the same file holds the order in which an inspection ends one, and `an_inspection_leaves_a_running_machine_that_stopped_answering` that it ends no running one.
That test also holds what the other requests to such a machine answer.
`only_an_operation_that_ended_a_ready_machine_loses_it` in `crates/soma-vmm/src/tests/pause.rs` holds which failures end a worker, over a test platform; the exit itself needs a machine that reached Ready, so no test here runs it.
`a_cleanup_whose_host_leaves_without_an_answer_finds_nothing_left` in `crates/soma-local/src/backend/kvm/host/tests/liveness.rs` covers a release whose host leaves first.
`the_watcher_says_that_the_machine_ended_until_it_is_heard` in `guest_end.rs` beside it covers a connect that fails and a line that is lost.
