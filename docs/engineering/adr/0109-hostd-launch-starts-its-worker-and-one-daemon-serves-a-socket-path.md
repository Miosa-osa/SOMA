# 0109 - A Launch starts its worker, a restart keeps running Instances, and one daemon serves a socket path

Status: Proposed

Amends: [ADR 0031](0031-persistent-host-runtime-ownership.md)

## Context

`soma-hostd` recorded a launched worker as assigned and never as running.
A restart could not tell a worker that served an Instance from one whose Launch had been interrupted, so it had nothing to keep an Instance by.

`daemon::serve` unlinked whatever was at its socket path before it bound.
A second daemon started on the same path took the socket from one that was still serving.
The comment beside it said the ledger's lock prevented that, and the ledger's lock says nothing about the socket path.

These changes are in the code, they change what a client of the daemon reads and what a restart does, and ADR 0031 and its amendment record none of them.

## Decision

### A Launch starts the worker

`crates/soma-hostd/src/instance/launch.rs` and `crates/soma-hostd/src/pool/start.rs` hold the rule.

- A Launch that has assigned a worker starts its Instance before it answers, and the pool writes a Running record for it.
- A start that fails releases the worker and fails the Launch.
- The worker's phase, as the daemon's `Live` reply states it, is therefore 5, running, for a launched Instance.
  Before, it was 4, assigned.

### A restart keeps running Instances

`crates/soma-hostd/src/pool/reconcile.rs` holds the rule.

- A daemon that opens a ledger keeps every worker the ledger shows as running, as an Instance this process adopted and did not launch, unless its launcher or a reboot proves that the worker is gone.
- A launcher that cannot tell has proved nothing, so its answer keeps the Instance too.
  The one launcher the daemon accepts keeps its workers in its own memory, so after a restart it can tell for none of them.
- No process outlives a reboot, so an Instance started in another boot is gone, whatever its launcher answers: its worker is closed, its resources are released, and it may be launched again.
  A Running record carries a digest of the kernel's boot id, in the fingerprint field that such a record left empty before.
  A record without one, or a boot that cannot be read now, proves nothing and keeps the Instance.
- A kept Instance is counted at the shape it was launched with, which can differ from the shape the restarted daemon is configured with.
  The ledger directory holds the shape behind each pool key in one checksummed file, `<key digest>.shape`, written before the first worker of that key.
  An Instance whose key has no such file, or one that cannot be read, is counted at the configured shape, and the reconciliation reports it with `capacity_restored` false and says so in the daemon's log line.
- A kept Instance is counted also when the capacity profile has no room for it, because it runs either way.
- Every running Instance is adopted, also when the pool is configured smaller than what it already owns; such a pool prepares no worker until it is below its maximum again.
- A kept Instance stays owned and addressable: a lookup by its identity is answered `Live`, and a listing includes it.
- A Launch that names a kept Instance with another operation is refused as occupied.
- A worker the ledger shows as assigned and not running is torn down at the restart as an interrupted Launch.

As first written, this record stated the rule and the code did not keep it.
Only an Instance the launcher reported alive was kept, and the restarted daemon's launcher reports unknown for every one, so a restarted daemon kept none.
A lookup answered `Unknown`, the capacity of the Instance was free again, and a second Launch of the same Instance was granted a worker while its machine could still run.
The test that supported the rule handed the first daemon's process table to the second.
A review found this and proposed that the daemon refuse to start over a Running record its launcher cannot tell about.
That was not done: with this launcher it would refuse every restart of a daemon that owns an Instance, and the volumes of the host are served by the same process.

### One daemon serves a socket path

`crates/soma-hostd/src/daemon.rs` holds the rule.

- A daemon takes an exclusive lock on `<socket>.lock`, a file beside its socket, before it probes, unlinks or binds, and holds it for as long as it lives.
  The file has mode 0600 and is never removed.
- A second daemon on the same path gets `DaemonError::Bind(EADDRINUSE)` while the lock is held, including while the first is between its bind and its listen.
  A lock file that cannot be opened or locked is `Bind` with the errno.
- The daemon also probes the socket with a connect that does not block, for a listener that takes no lock.
  A listener that answers, or whose backlog is full, is `Bind(EADDRINUSE)`; another probe failure is `Bind` with its errno.
- A socket left by a dead daemon, where the connect is refused, is replaced as before.

### The ledger retires in one sweep

Retiring closed workers walks the two queues of the ledger's index once for a whole batch, instead of once for each worker.
The same records are retired.

### A launch registers over a restart

`crates/soma-local/src/backend/kvm/runtime.rs` holds the rule, which applies only where launch ownership is on.

- A machine host connects to the daemon when it starts, and one that is kept prepared may wait there through a restart of the daemon, which closes that connection.
- A registration that could not be sent is made once more on a fresh connection, because the daemon never saw it.
- One that was sent and not answered is not made again, because the daemon may have carried it out; that launch fails, as before.

As first built the registration was tried once, so after a restart of the daemon each host prepared before it failed one create.

## Consequences

- A client that read phase 4 as "launched" must read 5.
- An Instance survives a restart of the daemon, and the capacity it holds is counted after the restart.
- A restart within one boot no longer frees the worker of an Instance whose machine died without a Destroy.
  It stays held, and counts toward the pool's maximum, until something destroys the Instance.
  An operator who has made sure that no machine of the host runs can instead stop the daemon and start it on an empty ledger directory, which also forgets every operation it could have answered as a replay.
- A capacity profile that is made smaller than what the kept Instances hold is exceeded by them, and the host admits nothing new until enough of them have ended.
- Capacity returns after the teardown that proves nothing of a worker is left, and not before it.
  One that proves less keeps its capacity counted, all but its concurrent-launch slot, until the daemon restarts: the ledger holds the worker as closed, so nothing tears it down again, and a restart counts only what is still open.
- A teardown whose first record could not be written tries it once more before the last one, because the ledger refuses the end of a worker it holds as running.
  When the end is still not on record, Destroy and the pool's release answer incomplete although nothing of the worker may be left.
  A repeated Destroy answers the same, and a restart in the same boot lists the Instance as running until it is destroyed again.
- In the library, `ReleaseEvidence::ledger` now says that the end of the worker is on record and not that every record was written, and the new `ReleaseEvidence::complete` includes it.
- The ledger refuses a record that may not follow the last one of its worker, before it writes it, so a reconciliation beside a Destroy cannot leave a ledger that no start reads.
- A Destroy of a kept Instance answers complete, because the in-process launcher has no process left to end.
  It says nothing about the machine, which its own host ends.
- The library surface of `soma-hostd` grows by `BootMark`, `WorkerLauncher::boot` with a default that reads the kernel's boot id, `Record::boot`, `WorkerLedgerEntry::boot` and `InProcessLauncher::booted`.
- The directory of the socket must be writable by the daemon, for the lock file.
- A daemon that runs out of descriptors or memory while it accepts waits 50 milliseconds and accepts again.
  Before, that one failure ended the daemon.
- A deployment that restarted the daemon by starting a second one over the first is now refused until the first has exited.

## Upgrade and rollback

- A daemon built before this change takes no lock on `<socket>.lock`.
  A daemon of this build cannot tell such a daemon, caught between its own bind and listen, from a dead one, and would replace its socket.
  The operating rule: stop the running daemon and wait for it to exit before a daemon of the other build is started on the same socket path, in either direction.
- A daemon built before this change wrote no Running record for the Instances it launched.
  By the rule above, the first start of this build over such a ledger treats those workers as interrupted Launches and tears them down.
  This was read from the code and not exercised; a host should be upgraded with no Instance owned by the daemon, or its operator should expect those Instances to end.
- A build of this change from before the rule on launchers that cannot tell closes every Running record at its first start, as described above.
- A Running record written before records carried their boot keeps its Instance across a reboot too, until the Instance is destroyed or the ledger is replaced.
- An older build ignores the boot of a Running record and the shape files.
  The Instances it launches carry neither, so a later build counts those of a key it holds no shape for at its own configured shape.
- A daemon built before this change that opens a ledger holding Running records was not examined.
  A rollback should be made only when the daemon owns no Instance.
- The ledger's own lock and its retirement files are covered by the amendment to ADR 0031, which forbids two builds on one ledger at the same time.

## Evidence

The authors of the changes reported these tests as passing, with in-process test launchers.

- `an_instance_launched_through_the_runtime_survives_a_restart_and_stays_addressable` and `a_restart_rebuilds_the_committed_capacity_of_every_retained_instance` cover the kept Instances over a process table that survives.
- `an_instance_a_fresh_launcher_cannot_probe_is_kept_and_never_given_a_second_worker` covers them over the empty table a restarted daemon has, with more Instances than the pool's new maximum.
  It fails without the rule above.
- `a_reboot_ends_every_running_instance_and_a_restart_within_the_boot_ends_none` covers the same boot, another boot, and a boot that either side cannot name, with the relaunch after each.
- `a_kept_instance_is_counted_at_the_shape_it_was_launched_with` restarts with a smaller memory shape over a profile too small for what is kept, and `a_kept_instance_of_unknown_size_is_reported_as_such` covers a ledger with no shape file and one with a damaged shape file.
- `a_destroy_during_a_reconciliation_leaves_a_ledger_every_later_start_reads` and `capacity_returns_only_after_a_teardown_that_left_nothing` cover the ledger and the capacity of a teardown.
- `a_claim_whose_teardown_left_something_gives_its_launch_slot_back` and `a_destroyed_instance_stays_destroyed_across_a_restart_or_is_not_reported_complete` cover the launch slot and a ledger that refuses one append or all of them.
- `a_second_daemon_never_takes_the_socket_of_one_that_still_answers` and `a_daemon_still_starting_on_a_path_keeps_it` cover the socket path.
- `a_daemon_out_of_descriptors_serves_again_once_it_has_some` runs the accept loop in a process with no descriptor left.
- `a_launch_registers_over_a_connection_the_host_closed_meanwhile` registers through a connection on which every send fails, with a daemon that serves; the connection had run out of its time and was not closed by a restart.
  `a_launch_that_may_have_reached_the_host_is_not_sent_again` covers the other half.
- `old_closed_workers_are_retired_and_open_ones_never_are` covers what a retirement removes; nothing measures its cost.

No test opens a ledger written by an older build.
The author of the first form of this record did not rerun the tests; the tests of `soma-hostd` were run on a Linux x86_64 host when the rule on launchers that cannot tell was written.
The daemon binary itself was not killed and restarted in a test, and no host was rebooted: the tests give the launcher the boot.
Nothing was run on KVM.
