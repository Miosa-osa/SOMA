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

`LocalRuntime::suspension_tenant` is a new public method that returns the tenant a Suspension was sealed for.

ADR 0034 asks, in its verification gates, that two concurrent resumes of one Suspension produce two private heads and leave it unmodified.
The code decides the other way: one Suspension resumes once, and a second resume is refused while the first holds it.
This record states the code, and the gate in ADR 0034 waits for the same decision.

### A checkpoint is synced before its receipt

`crates/soma-local/src/backend/kvm/checkpoint/seal.rs` syncs every artifact of a checkpoint before the rename that publishes it, and syncs the rename before the receipt is answered.
A sync that fails fails the checkpoint.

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
- The directory lock on socket names excludes only processes of this build.
  A process built before it unlinks a name it could not connect to, and a machine host built before it unlinks its Instance's name by path when it leaves, whoever holds the name by then.
  Machine hosts keep running across an upgrade, so such a host can take the name of a host of this build.
  A host of this build looks at its own name every fifteen seconds; one whose name is gone or names another socket shuts its listener and releases its machine, and removes neither the name nor the jail record unless they are still its own (`crates/soma-local/src/backend/kvm/host/serve/named.rs`).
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

- `one_resume_at_a_time_holds_a_suspension_and_an_interrupted_one_is_remembered` and `a_sweep_removes_what_nobody_holds_and_leaves_what_is_in_use` cover custody and the sweep within one process.
- `a_connect_that_fails_for_another_reason_keeps_the_socket_and_claims_no_absence` covers the socket.
- `a_release_removes_a_dead_name_and_never_a_name_a_host_answers_on` in `crates/soma-local/src/backend/kvm/host/tests/naming.rs` covers the name a release removes.
- `a_lookup_never_removes_a_name_and_the_next_host_to_bind_it_replaces_it`, `a_host_that_saw_a_dead_name_looks_again_under_the_lock_before_it_replaces_it` and `a_host_that_stops_leaves_a_name_another_host_took` in the same file cover the lookup, the bind under the lock and the stop.
  They use real sockets in a temporary directory and no machine.
- `a_root_that_cannot_be_opened_does_not_vouch_for_its_leaves` covers the cgroup root, over ordinary directories.
- `a_host_whose_name_was_taken_stops_serving_and_leaves_the_name_alone` in `crates/soma-local/src/backend/kvm/host/serve/named.rs` covers the host that looks at its own name, with a short interval and no machine.

The tests in `crates/soma-local/tests/docker_lifecycle.rs` need a Docker daemon and are ignored without one; no gate runs them and no run of them is retained.
No test covers two processes of different builds on one state root, and no test shows that a checkpoint survives a loss of power.
The author of this record did not rerun the tests.
Nothing was run on KVM, and no checkpoint was timed.
