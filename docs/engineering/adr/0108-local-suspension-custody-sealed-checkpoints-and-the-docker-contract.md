# 0108 - Suspension custody, synced checkpoints, honest cleanup and the Docker contract in the local runtime

Status: Proposed

## Context

Several rules of `soma-local` changed in one round of defect fixes and were recorded nowhere.

A Suspension had no owner while it was being resumed.
Two resumes of one Suspension, in one process or in two on the same state root, could both launch from the same members, and a resume that died left nothing that said whether a machine had run.
Plaintext made from a Suspension stayed on disk after a crash.

A checkpoint's receipt was answered before its artifacts were on stable storage.

On the KVM host a machine socket was unlinked on any connect error, which orphaned a running machine after a transient failure, and a cleanup reported a cgroup leaf as vacated when the cgroup root could not be opened or locked.

The Docker backend reported outcomes it could not back: a stop that failed, a timeout that cost the sandbox, an output limit that was not applied, and a missing container reported as a guest's exit.

## Decision

### Who holds a Suspension

`crates/soma-local/src/suspension/custody.rs` holds the rule, and it amends the suspension lifecycle of [ADR 0034](0034-per-sandbox-state-and-suspension.md).

- A resume, a discard and an expiry each take a claim on the Suspension: an exclusive advisory lock on a file of the store, which the kernel releases when its holder ends.
  One Suspension has one of them at a time, across every process that shares the state root.
- A caller that finds the claim held is answered `Backend(ResourceConflict)`.
- Before a resume launches, it writes a mark, durably, that names the operation and the Instance it is launching.
  When the launch has produced an Instance it adds a line that says so.
- A mark whose claim is free names an Instance that may be running from the Suspension.
  Whoever claims the Suspension next settles that first, from the Instance's own record, as [ADR 0105](0105-bounded-termination-waits-and-launch-settlement.md) decides.
  Before, the settlement read the existence of the Instance's directory, and a resume whose launch had failed and released its host got its Suspension destroyed.
- A directory of decrypted or not yet sealed members is held by a lock of the same kind for as long as its user lives.

`crates/soma-local/src/suspension/sweep.rs` removes what nobody holds.
A runtime sweeps when it opens, and one thread for each process sweeps the root every ten minutes after that.
The sweep removes plaintext no living process holds, seals that never became a Suspension, and Suspensions that expired or were resumed.

### A suspension whose answer was lost is answered again

The identity of a Suspension is derived from the Instance and the operation that suspended it.
The same suspension sent again, for the same tenant, is answered with the receipt the engine kept and what the sealed header says: the identity, the expiry and the size.
`Engine::suspension_receipt` is the new public method that reads that receipt.
Before, every attempt drew a random identity, so a repeat staged an empty directory, failed to seal it and answered a store failure every time, and the sealed state could not be named until it expired.

- The identity can be computed by whoever knows the Instance and the operation, so it is not a secret.
  What keeps another tenant out is the tenant in the sealed header, as before.
  A repeat for another tenant is answered as a Suspension that does not exist.
- A repeat that arrives while the first attempt is still at work is answered `StateStore(Conflict)` at once and touches nothing of it.
  The loopback API answers that as the `429 turn_busy` or the retryable `500 state_store_failure` of [ADR 0115](0115-platform-only-host-routes-and-admission-refusals.md), by the version the request states.
- An operation used again after the Instance was launched again is refused as `OperationConflict`, with nothing read, while the Suspension it named before is still here.
- A caller that states no operation cannot repeat it: the loopback API draws one for each such request.
- A repeat is still answered with a store failure when nothing is held any more: the Suspension was resumed, discarded or swept, its seal failed or was cut short by a crash after the machine ended, or an older build sealed it under a random identity.
  The loopback API calls that failure retryable, although no repeat changes it.
- A repeat that finds the Suspension expired and not yet swept is answered as expired.
- A repeat after the record of the ended Instance was released finds no Instance, or the conflict above, although the Suspension may still be held.

None of these answers is gated on the API version: a repeat used to fail with a retryable `500` every time, and the codes are ones the listener already used.

`LocalRuntime::suspension_tenant` is a new public method that returns the tenant a Suspension was sealed for.

ADR 0034 says that a Suspension is addressed by an opaque random identity, and this record changes that to the derived one.
It also asks, in its verification gates, that two concurrent resumes of one Suspension produce two private heads and leave it unmodified.
The code decides the other way: one Suspension resumes once, and a second resume is refused while the first holds it.
This record states the code, and the gate in ADR 0034 waits for the same decision.

### A machine that cannot be suspended runs on

A guest that has acknowledged a suspension has retired its session, so a capture that refuses after that ends the machine with nothing saved.
What a capture would refuse for how the machine is built or sized is therefore refused before the guest is told (`crates/soma-kvm/src/x86_64/snapshot/capture/admission.rs`).

- A machine that serves a volume, a scratch disk included, is refused and runs on.
  Before, the guest was told first and the machine was lost, which by reading the code was every suspension of a sandbox whose Generation declares a volume.
- A machine that holds plugged memory, or was offered memory its guest has not plugged yet, is refused and runs on.
  The loopback API asks for the boot size first, also when nothing is plugged, so an offer the guest never took is withdrawn and does not refuse every suspension.
  When the sandbox was not suspended after all, it asks for the earlier size, which can take as long as a live grow.
  A restart of the service before that leaves it at its boot size until its owner resizes it.
  A memory size the owner asked the same service for meanwhile is asked for instead, unless the host refused it: the host may have served it before the boot size, which then took it away.
  One that arrives while the size is given back is asked for once more.
  Automatic sizing rests while the suspension is at work and its range is not touched, so what the owner sets meanwhile stands and a restart of the service in between does not lose it.
  As first built, the range was removed, also on disk, and then put back over whatever the owner had set.
  One suspension of a sandbox is at work in the service at a time, whatever its `operation_id`: the size the first gives back would make the second refuse.
  The guest may take less than it had, which goes to the service log only, and an offer the guest had not finished taking is not made again.
- A paused machine is refused and stays paused, because its guest cannot retire its session.
  Before, the refusal was read as a failed suspension, and the machine was released with nothing saved.
- The host lowers its own link gate once the guest has acknowledged.
  Before, nothing lowered it and the capture refuses a raised one, so by reading the code the suspension of an unjailed sandbox whose network had been activated ended it too.

The loopback API answers each refusal with the existing `501 unsupported_backend`, whatever version the request states, because the old answer reported a sandbox that had ended.
In `soma-kvm`, `CapturePoint::Acknowledged` carries a `SuspendAdmission`, which only the new `SandboxMachine::admit_suspension` gives, so a suspension that was not admitted does not compile.
None of this has run on a KVM host.

### A checkpoint is synced before its receipt

`crates/soma-local/src/backend/kvm/checkpoint/seal.rs` syncs every artifact of a checkpoint before the rename that publishes it, and syncs the rename before the receipt is answered.
A sync that fails fails the checkpoint.

### A record is reported as written only when no sync that could cover it failed

This holds for the state store on a root whose filesystem is synced as a whole, which is Linux on x86_64.
Writers of one process share such a sync, and the kernel reports a writeback error once, so a sync can succeed although the data of an earlier write never reached the disk.

- A write begins at the barrier before it puts anything on the filesystem (`SyncBarrier::begin` in `crates/soma-local/src/file_store/barrier.rs`).
- It is reported as durable after a sync that started when its bytes or its link were already there and that succeeded, and only when no sync that ended since the write began has failed.
- As first built a writer was known to the barrier only once it asked for its sync, so one whose bytes a failing sync had covered while it was still writing was told of the next sync's success.
- The limit: the barrier sees the syncs of its own process.
  A writeback error that a sync of another process on the same filesystem was the first to be told of is not seen by this one.

### A cleanup claims only what it saw

- A lookup never unlinks a machine host's socket.
  A connect the kernel refuses answers that nothing serves the Instance and leaves the name, and a connect that fails for another reason claims no absence.
  The name of a dead host is replaced by the next host that binds it, which looks and unlinks under a lock on the socket directory, so a host that looked before another bound cannot unlink the socket that one bound.
  The release of an Instance that finds no host removes the dead name the same way, under the same lock and after looking again, so a destroyed Instance whose host was killed leaves no name behind.
  A killed host's name otherwise stays until one of the two happens: an Instance that is never launched again and never destroyed keeps its dead name in the socket directory.
  A host that stops removes its name only while the name is still the socket it bound.
  As first written, this record said a socket was unlinked only when its listener was proven dead; a lookup and a bind both unlinked by name after a refused connect, with no lock, so a caller that had seen a dead name could unlink the socket a new host had just bound, and a host that kept its machine alive was then unreachable.
- When the live cgroup root cannot be opened or locked, the cleanup of an Instance nobody serves fails with a cleanup failure unless its leaf is provably absent.
  Before, it reported the leaf vacated and the cleanup complete, and the engine released an identity nobody had looked at.

### A caller outwaits the command it asked for

A command may be admitted with a timeout of up to an hour.
A layer that stops waiting before the command has ended leaves an outcome nobody observed, and the engine releases the machine for it.
As built before, the client of a machine host stopped after 330 seconds and a machine outside a jail after 300, whatever the command's timeout was, so a longer command cost its sandbox.

Each wait is now derived from the command's own timeout and is longer than the one inside it.

| Who waits | For how long |
| --- | --- |
| The guest agent | the timeout, a quarter of a second at most to end the process group, and until 5 seconds after the timeout to deliver the report; half a second in a Generation captured before this change |
| The host's end of the guest exchange | the timeout and 10 seconds, `EXECUTE_DELIVERY_GRACE` in `crates/soma-guest/src/control/deadline.rs` |
| The machine's session, in a jail or outside one | the timeout and 30 seconds, and 150 seconds for a request of the worker's own that may be in front, `command_ceiling` in `crates/soma-vmm/src/sandbox/operations.rs` |
| The supervisor of a jailed worker | 30 seconds more than the session, then up to 30 seconds for each window of the output it reads back |
| The client of the machine host, once the host has taken the command | the timeout and seven and a half minutes, for each line of the answer, `answer_ceiling` in `crates/soma-local/src/backend/kvm/host/command.rs` |
| The client of the machine host, before that | 17 minutes, after which nothing was sent, `TURN_CEILING` in `crates/soma-local/src/backend/kvm/host/mod.rs` |
| The engine, the loopback API and the runner | until the backend answers; neither has a clock on a command, and one whose caller has gone runs to its end |

- The time a reader of a streamed command takes is not counted by the supervisor or by the client.
  The serve loop and the runner bound it over the whole stream.
- A machine host answers one caller at a time, and the Instance turn does not keep every other request away.
  A checkpoint and a workspace change take no turn, more than one checkpoint can be waiting, and a request whose caller died after it was sent, such as a recursive remove of up to an hour, is served to its end after its turn was freed.
  So no fixed allowance for what is in front holds, and a client does not send its request until the host listens to it (`crates/soma-local/src/backend/kvm/host/transport.rs`).
  It first writes more blanks than the socket holds unread, and that write ends only when the host has accepted the connection and begun to read.
  A client whose write does not end in time closes the connection.
  Its request was never sent, so the host never serves it, and neither a command nor a release that somebody gave up on runs later.
  The time it waits is one deadline over the whole write.
  As first built it was the write timeout of the socket, which starts again for each write, so every wait for a turn in this record lasted twice what is stated here.
- Whatever else fails before the first byte of a request is answered the same way: a connect that fails for a reason of the client's own, such as a full descriptor table, and a host that hangs up before it listens (`NOT_SENT` in `crates/soma-local/src/backend/kvm/host/transport.rs`).
  Only a name that is not there, or that the kernel says nobody listens on, answers that the host is gone.
  As built before, such a failure was `Unavailable`, which the engine reads as an outcome nobody observed: a command or a suspension that was never sent released a healthy sandbox as soon as the release could connect again.
  A host that died while a caller waited for its turn therefore answers that caller as busy, and the request sent again finds it gone.
  A request that was cut short while it was sent may have been read, and stays `Unavailable`.
- A command given up this way is `BackendFailureKind::MachineBusy`, a refusal that ran nothing: the sandbox is kept, and the same command may be sent again.
  The loopback API answers `429 turn_busy`, retryable, to a request that states 1.18 or later, and `503 backend_unavailable`, as before, to every other one.
  The runner answers `429 SANDBOX_BUSY`, and the command line `turn_busy`.
  The message on every surface says that the sandbox's machine could not take the request and that nothing was done, which holds for each of these causes.
  As first built it said that the sandbox had served other requests for the whole wait, and the runner added `sandbox_alive`, which a host that died while its caller waited makes untrue.
  The MCP server answers the new code `busy` with `retryable` true, through the new `RuntimeFailureKind::Busy`.
  As first built it answered `conflict` with `retryable` false, which told an agent not to send again a call that had done nothing.
  A tool call states no API version, so the new code is not gated; a client that does not know it reads `retryable`.
- A machine host that hangs before it takes a command costs its caller 17 minutes and no sandbox.
  One that takes it and never answers keeps its caller, and the Instance turn that caller holds, for the timeout and seven and a half minutes, where it was 330 seconds before.
  A destroy that ends commands does not wait for the turn, but its release waits for the same host, fails after two minutes as it did, and is sent again.
  A release that failed so is no longer left with the host, so only the destroy sent again ends the machine.
  A host that died closes its connection, and its caller learns that at once.
- A report that reaches the host more than 10 seconds after the command's timeout still costs the sandbox, as does one the guest agent cannot deliver within its own limit.
  Before this change the host allowed one second.
- A service or a command line that dies while its command waits or runs leaves the record of a command nobody is running, and the next command releases the machine for it, as before.
- The time a jailed command's output takes to cross is bounded for each window and not in all, and the client gives all of it four minutes.
  A supervisor that is slower than that for 16 MiB still costs the sandbox.
- An answer may be as long as four times the largest output a command may keep, and one mebibyte more.
  Output crosses as a JSON array of numbers, up to four characters for a byte.
  With the former limit of 64 MiB a result close to 16 MiB of bytes above 99 was refused by the client, and its sandbox was released.

Every request to a machine host waits for its turn the same way, and its own time starts when the host listens.

- A filesystem call, a terminal call, a suspension and a checkpoint wait 17 minutes for their turn, which outlasts one checkpoint.
- A filesystem call whose own caller goes away while it waits gives up its turn, and is not sent ([ADR 0115](0115-platform-only-host-routes-and-admission-refusals.md)).
  A suspension whose turn does not come leaves the sandbox running and is answered like the command above; before this rule it released the sandbox.
- A pause, a resume, a resize, a workspace change, an inspection and a release wait two minutes for their turn, and an egress change does too when it goes to the host's own socket.
  Automatic sizing waits 10 seconds and decides again ([ADR 0111](0111-loopback-suspension-tenancy-volume-release-and-resize-answers.md)).
  A workspace change can itself take a quarter of an hour behind a guest that is slow to flush ([ADR 0090](0090-keep-alive-required-preparation-and-prewarm-revision.md#a-guest-that-is-slow-to-flush-or-to-stop)), and one of the others sent meanwhile is refused.
  None of these takes the Instance turn, so one that is sent while the host runs a longer command is still answered as failed or unconfirmed, but the host no longer applies it later.
  A checkpoint that gave up is answered as unconfirmed, although none was made.
- What a host has begun it finishes, whether or not its caller still waits.
  A workspace change needs several answers of the host daemon, and one of them is waited for without a limit, so its caller can be told of a failure and the change still be applied.
  It does not release the sandbox.
- A public HTTP/3 connection that carries nothing for 300 seconds is closed by its transport, so a buffered command that is silent for longer loses its answer there.
  The command and its sandbox are not affected.

### What the Docker backend answers

The rules are in `crates/soma-local/src/backend/docker`.

- A stop asks the container to end and kills it after a grace period; it reports whether the processes ended without being killed.
- A command that runs past its timeout or its output limit is stopped inside the container, and the sandbox is kept.
  A command that cannot be proven stopped is a failure that releases the container.
- The output limit is applied to what a command writes.
- A container that is gone is reported as a lost sandbox, not as a guest's exit status.
  A non-zero exit of the Docker client counts as the command's only while the container is still there to have run it.
- A container is recorded as cleaned only when its removal was proven.
- A resize reports the limits the container was created with and refuses to change them.
- A command that carries an environment, a working directory, a user or standard input is refused as unsupported and the sandbox is kept, which ADR 0105 records for every backend that does not deliver a context.
- A launch that names a durable volume, asks for a windowed egress or resumes a Suspension is refused as unsupported before a container is created (`crates/soma-local/src/backend/launch_refusal.rs`).
  Before, the container was started without it and answered as ready.
  A launch that also requires a prepared machine is refused for that first, as before.

### What the macOS development backend answers

The rules are in `crates/soma-local/src/backend/macos`.

- A command that times out or exceeds its output limit, and could be stopped only by deleting its machine, fails as a backend failure without the output it had written, in a one-shot run too.
  Before, it was answered with a status, and its record stayed active over a machine that was gone.
- A release of a container the runtime does not hold answers that nothing was owned, where it failed.
  A release that deleted the container and then could not verify its published ports fails, and the same release sent again gets that answer too, with the ports still unverified.
- A create that the CLI refused, and after which the runtime holds no such container, fails with the create's own reason, where it failed as an incomplete cleanup.
  One that was cut short still fails as an incomplete cleanup, because the runtime may still be making the container.
  The release that follows a failed create looks for the container itself, so it answers that nothing was owned when there is none.
- A launch that names a durable volume, asks for a windowed egress or resumes a Suspension is refused as unsupported, by the same rule as on Docker.
- A non-zero exit of the `container` CLI counts as the command's only while the container is still running to have run it, as on Docker.
  A container that stopped, or was gone before the command or after it, is reported as a lost sandbox.
  Before, the CLI's own exit status was answered as the command's, and a container gone before the command was reported as an isolation failure.
  The CLI's own error over a container that still runs, such as for a program the image does not have, is still answered as the command's status, and so is every error of the CLI in a one-shot run.
- The timeout of a `container` CLI call also bounds the wait for its output, with one second more to read what is left.
  Before, a process that held the pipe open after the CLI had ended held the caller for as long.
  A call whose output did not end in time has timed out, even when the CLI itself had exited.

These changes were type-checked, and their status mapping, the checks before a command and after a failed one, and the bound on the output were tested on Linux, with a scripted runner or ordinary processes in the place of the CLI.
Nothing was run on macOS, and the release of an absent container and the refusal of a launch there have no test.

## Consequences

- A caller that resumes, discards or lets expire a Suspension another caller is working on must treat `Backend(ResourceConflict)` as "in use, send again".
- A Suspension whose interrupted resume cannot be settled stays busy until the record of its Instance settles; nothing times that out.
- A checkpoint takes as long as its artifacts take to reach stable storage, and a checkpoint that was answered survives a loss of power.
  Figures for checkpoint time measured before this change exclude that time.
- A cleanup on a host whose cgroup root is unreadable now fails and is retried, where it used to succeed.
  A sandbox on such a host cannot be released until the root can be read again.
- A Docker sandbox survives a command that timed out, and a caller that relied on the timeout ending the sandbox must destroy it.

## Upgrade and rollback

- A process built before this change takes no claim, writes no mark and holds no lock on the plaintext it makes.
  To this build a Suspension such a process is resuming looks free.
  The plaintext such a process is sealing or has opened lies under `staging` and `open` in the suspension store, which are the two directories this build sweeps, so it looks abandoned and the next sweep removes it under the process that is using it.
- A process built before this change does not look for a claim either, so after a rollback it can resume a Suspension that a process of this build holds.
- The operating rule: stop every older process that uses the state root, and wait for its resumes to end, before a process of this build is started on it, and the same in the other direction for a rollback.
- A mark left by this build is ignored by an older build, so a resume interrupted before a rollback is not settled until this build runs again.
- An older build seals a Suspension under a random identity, so a suspension it answered or lost is not found by its repeat here, and one this build sealed is not found by a repeat sent to an older build.
  A resume or a discard by the identity that was answered works in either build.
- A machine host keeps running across an upgrade of the service, so a client and its host can be of different builds.
  A new client of an older host whose machine is in a jail gets the whole timeout and answers of any admitted size, because that host already waited for the command's own timeout and wrote answers without a limit.
  Waiting for the turn needs nothing of the host, because a host of every build drops a line of blanks, so it holds with an older one as well.
  A machine host of an earlier release, in a jail or not, ends a machine launched without `keep_alive` when a command ends more than 30 minutes after the request before it.
  It asks itself to stop once 30 minutes have passed since a request last ended, reads that when the command is over, and does not look again whether the machine was used.
  The caller has its answer by then, the record reads active, and the sandbox is gone at the next request.
  A client cannot prevent it, because the host serves nothing while the command runs; it lasts until the Instance is launched again.
  An older host also reads a command's report for one second after its timeout, and not for ten.
  An older host whose machine is not in a jail still ends every command after 300 seconds and releases the machine; the client cannot tell such a host apart, and only a new launch of the Instance ends that.
  An older client of a new host still stops after 330 seconds and refuses an answer over 64 MiB, as it always did.
  It sends its request at once, so what it gave up on is still served, a release included.
- The directory lock on socket names excludes only processes of this build.
  A process built before it unlinks a name it could not connect to, and a machine host built before it unlinks its Instance's name by path when it leaves, whoever holds the name by then.
  Machine hosts keep running across an upgrade, so such a host can take the name of a host of this build.
  A host of this build looks at its own name every fifteen seconds; one whose name is gone or names another socket shuts its listener and releases its machine, and removes neither the name nor the jail record unless they are still its own (`crates/soma-local/src/backend/kvm/host/serve/named.rs`).
  It kills the machine's jailed worker in the same step, so a command that is running does not keep the machine alive: the command is lost and its caller is told the machine is unavailable.
  A machine that is not in a jail has no worker to kill, so its host leaves when the request it is serving ends, which for a command is its own timeout, up to an hour, and thirty seconds more.
  A machine host of an earlier build ends such a command, and releases its machine, after five minutes whatever its timeout.
  A caller that stays connected and stops reading its answer adds to both: the host gives such a caller up when it has not taken a whole line two and a half minutes after the line was begun, and releases the machine only then (`answer_within` in `crates/soma-local/src/backend/kvm/host/channel.rs`).
  The lines of one streamed command's output share one such limit, and the line that ends the stream has its own.
  As first written, this record did not name that case, and the host waited for such a caller without a limit.
  Until it has looked, two hosts can hold a machine for one Instance, and the machine of the displaced one is ended, not kept.
  That holds for a machine launched with `keep_alive` as well: before, a host that had lost its name kept such a machine running where nothing could reach it.
  This build cannot stop an older process from unlinking a name; it only bounds how long the displaced host stays.
  An earlier revision of this decision recorded no row for it, although ADR 0087 and ADR 0099 both rest on older machine hosts running on across an upgrade.
- A machine host built before the jail record writes none.
  A release that finds neither host nor record reclaims the leaf a launch names after its Instance, so the jail of such a host is not reported gone while it is there (ADR 0098).
  Such a host holds no lock on that leaf, so the reclaim kills its worker even while the host runs.
  A launch of this build for the same Instance, which can happen once the older host's socket name no longer answers, kills nothing: it is refused with a resource conflict while that leaf holds a process.
  A prepared worker such a host claimed has a leaf this build cannot name, and a release of its Instance after the host has gone still answers complete.
  The operating rule above covers both: no older machine host is left running when this build starts.

## Evidence

The authors of the changes reported these tests as passing.

- `a_suspension_whose_answer_was_lost_is_answered_again_and_resumes` and `a_suspension_under_an_identity_in_use_is_refused_with_nothing_touched` in `crates/soma-local/src/runtime/suspension/here/tests/flow.rs` cover a repeated suspension over a real suspension store and a test backend.
- `one_resume_at_a_time_holds_a_suspension_and_an_interrupted_one_is_remembered` and `a_sweep_removes_what_nobody_holds_and_leaves_what_is_in_use` cover custody and the sweep within one process.
- `a_connect_that_fails_for_another_reason_keeps_the_socket_and_claims_no_absence` covers the socket.
- The same test covers the kind such a connect answers, and `a_host_that_hangs_up_before_it_listens_was_sent_nothing` in the same file covers a host that goes away before it listens, both over real sockets and with no machine.
- `a_release_removes_a_dead_name_and_never_a_name_a_host_answers_on` in `crates/soma-local/src/backend/kvm/host/tests/naming.rs` covers the name a release removes.
- `a_lookup_never_removes_a_name_and_the_next_host_to_bind_it_replaces_it`, `a_host_that_saw_a_dead_name_looks_again_under_the_lock_before_it_replaces_it` and `a_host_that_stops_leaves_a_name_another_host_took` in the same file cover the lookup, the bind under the lock and the stop.
  They use real sockets in a temporary directory and no machine.
- `a_root_that_cannot_be_opened_does_not_vouch_for_its_leaves` covers the cgroup root, over ordinary directories.
- `a_host_whose_name_was_taken_stops_serving_and_leaves_the_name_alone` in `crates/soma-local/src/backend/kvm/host/serve/named.rs` covers the host that looks at its own name, with a short interval and no machine.
- `a_displaced_host_ends_a_machine_that_is_running_a_command` in the same file covers the worker that is killed, with an ordinary child process in its place.
- `a_streaming_caller_that_never_reads_does_not_hold_the_loop` in `crates/soma-local/src/backend/kvm/host/serve/requests/unread_tests.rs` covers the caller that stops reading, with a socket in the place of the worker and a limit of 200 milliseconds.
- `a_streaming_caller_that_takes_every_line_just_in_time_does_not_hold_the_loop` in the same file covers the caller that is slow over the whole stream, and that the machine still answers the next command.
- `a_caller_that_takes_a_line_too_slowly_is_given_up` in the same file covers one that takes a line in pieces.
- `a_suspension_is_refused_beforehand_for_what_its_capture_would_refuse`, `a_networked_machine_whose_guest_acknowledged_a_suspend_can_be_read` and `a_suspend_never_reaches_a_paused_guest` cover what is refused before the guest is told and the link gate, on the device bus and the session and not on a machine.
- `a_grown_sandbox_that_was_not_suspended_is_given_its_memory_back` and `a_suspension_withdraws_memory_that_was_offered_and_never_plugged` cover the sizing of the loopback API against a route double.
- `every_wait_around_a_command_outlasts_the_one_inside_it` in `crates/soma-local/src/backend/kvm/host/tests/command.rs` compares the waits of the session, the supervisor and the client for timeouts up to the largest; no command was run for longer than the former limits.
- `a_call_whose_turn_does_not_come_was_never_asked` and `the_wait_for_an_answer_starts_when_the_host_listens` in the same file cover the turn, over real sockets with a listener in the place of a host.
  Neither the turn nor the longer delivery limits have run with a machine, because nothing here ran on KVM.
  The first of them measures the wait of a caller that is never listened to against the turn it was given.
- `a_call_the_sandbox_was_too_busy_for_may_be_sent_again` in `crates/soma-mcp/src/local/failure_tests.rs` covers the MCP answer.
- `a_writer_that_commits_after_a_sync_failed_over_its_data_is_told_of_it` in `crates/soma-local/src/file_store/barrier_tests.rs` covers the write a failing sync covered before it was committed, with a closure in the place of the sync.
- `a_command_that_was_never_sent_leaves_the_sandbox_serving` and `a_suspension_whose_turn_never_came_leaves_the_instance_running` in `crates/soma/tests` cover what the engine does with it, over a test backend.
- `the_largest_admitted_output_is_read_whole` in the same file covers the longest answer, over a socket in the place of a host.
- `a_command_stopped_with_its_machine_is_a_failure_that_names_why` covers the macOS status mapping.
- `a_failed_command_is_the_commands_only_while_its_machine_runs` and `a_pipe_held_open_by_a_stranger_does_not_outlast_the_timeout` in `crates/soma-macos/src/tests` cover the macOS check after a failed command and the bound on its output.
- `a_refused_create_that_made_no_container_reports_its_own_failure` and `a_refused_one_shot_that_made_no_container_reports_its_own_failure`, in the same tests, cover a container that was never made.
- `a_command_for_a_machine_that_is_already_gone_is_not_sent_and_says_so`, beside them, covers a container that is gone before the command.
- `a_launch_that_asks_for_what_a_container_cannot_have_is_refused_before_one_is_created` in `crates/soma-local/src/backend/docker/launch.rs` covers the refusal, and asks no daemon.

The tests in `crates/soma-local/tests/docker_lifecycle.rs` need a Docker daemon and are ignored without one; no gate runs them and no run of them is retained.
No test covers two processes of different builds on one state root, and no test shows that a checkpoint survives a loss of power.
The author of this record did not rerun the tests.
Nothing was run on KVM, and no checkpoint was timed.
