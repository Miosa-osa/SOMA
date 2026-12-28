# 0098 - A volume destroy names its Instance, and launch ownership has its own switch

Status: Proposed

## Context

Two defects in how a host uses `soma-hostd` needed a change to an interface.

The first is SOMA#268.
`POST /v1/volumes/destroy` carries an `instance_id`, and the daemon's `VolumeDestroy` frame carries it too, but the store's `VolumeStore::destroy` took only the volume.
A destroy therefore erased a volume whatever Instance the request named, including one the volume was never bound to.
The tenant boundary held, because `soma-api` checks the volume's owner first, but inside one tenant any Instance identity was accepted.
A detach already refuses an Instance the volume does not belong to.

The second is SOMA#216 and SOMA#217.
`SOMA_HOSTD_SOCKET` turned on two things at once: the durable volume store in `soma-api`, and launch ownership in `soma-local`, where every launch registers with the daemon and claims a worker of its pool.
A host that wanted the volumes alone had to run a launch pool sized for every machine it would ever run.
A daemon run with an empty pool refused every create on the host.
The volume store is keyed by Instance identity and never reads the daemon's Instance table, so a volume needs nothing of launch ownership.

## Decision

### A destroy is refused unless it names the bound Instance

`VolumeStore::destroy` takes the volume and the Instance the caller names.
The directory store refuses with `VolumeError::InstanceMismatch` when a record of the volume exists and names another Instance.
The refusal comes before the `DestroyBegin` record, so the file, the data key, the sidecar and the records are unchanged.
The check applies to an attached, a detached and a deleting volume alike.

A volume with no record is destroyed for any Instance, as before.
Nothing is left to protect, and a replay after a lost answer must still succeed at the daemon.
Through `soma-api` that holds for the platform only.
The first accepted destroy ends the tenant's ownership of the volume in the service's records, so the tenant's own replay is answered `404 VolumeMissing` before the daemon is asked.
Answering it as a success would need a record of what the tenant destroyed that outlives a reboot, and answering every unknown volume so would tell a tenant whose attach is still in flight that it destroyed something.
After a reboot that lost the records the same `404` may name a volume that still exists, which an attach makes the tenant's again.
A destroy the store finishes on its own at open names no Instance and is not checked.

The daemon answers the new failure code `VolumeInstanceMismatch`, wire value 20.
`soma-api` renders it as `409 VolumeInstanceMismatch`, not retryable.
The existing codes keep their values and meanings.

A detach that names the wrong Instance still answers `VolumeBusy`.
It was left as it is so that a caller matching on that code is not broken.

### Launch ownership is switched by `SOMA_HOSTD_LAUNCH_OWNERSHIP`

`soma-local` reads `SOMA_HOSTD_LAUNCH_OWNERSHIP` beside `SOMA_HOSTD_SOCKET`.
The values `off`, `0` and `false` keep launches in the process that starts them, exactly as on a host with no socket, and the daemon is not dialled for a launch.
Every other value, and no value, leaves a configured socket owning launches as before.
The volume routes, the volume binding of a start, and the workspace and checkpoint volume calls read `SOMA_HOSTD_SOCKET` alone and are not affected.

The default was not changed in this round.
A host that registers its launches today keeps doing so until its operator sets the switch.

This does not close SOMA#216.
A host that sets `SOMA_HOSTD_SOCKET` alone behaves exactly as it did before this change: every launch registers with the daemon, and a daemon with an empty pool still refuses every create.
SOMA#216 reproduces from a deployment drop-in that sets the socket alone, and that file is outside this repository.
Until the default changes, that drop-in must add `SOMA_HOSTD_LAUNCH_OWNERSHIP=off` for the host to take creates.

## Consequences

- A control plane that sent a destroy with an `instance_id` other than the volume's own now receives `409 VolumeInstanceMismatch` and the volume stays.
  This is the one behavior a correct caller can observe, and it is the defect being closed.
- A `soma-api` older than this change that meets code 20 from a newer daemon answers `500 volume_refused`, because it reports a code it does not know as a number.
  The two are released together.
- `VolumeStore` is a public trait of `soma-hostd`, and an implementation outside this repository must add the Instance argument.
- A host with the switch off reports an Instance another process holds as unavailable rather than unsupported, because nothing records that it exists elsewhere.
  It also gets none of the daemon's capacity gates for launches, which were counting every machine as the pool's one shape.
- Whether the default should become volumes only is left to an owner.
  SOMA#216 expects a socket to mean the volume store and nothing else, which would change what an existing host does on upgrade.
  SOMA#216 stays open until that is decided, because the switch only gives an operator the means to opt out.

## Not decided here

SOMA#218 asks the daemon to reclaim a worker whose machine is gone.
With the in-process launcher a worker always probes alive, so the daemon has no evidence to act on.
One design is to record the peer process of the connection that launched an Instance, read with `SO_PEERCRED` and held as a pidfd, and to let reconciliation release an Instance whose process has exited.
That adds a field to the durable ledger record and changes what the Host trusts, and it must be shown on a host where a machine process is killed while its Instance is registered.

Nothing in this change releases an Instance early.
When a cleanup cannot prove the jail was killed, reaped and removed, the backend answers a cleanup failure and the Host keeps its record of the Instance, its worker and its capacity.
The worker, its memory and its volume lock may still exist then, so giving the slot to another launch would over-admit the host.
The backend keeps the Instance and what names its jail, and the machine answers no other request.
A repeated destroy tries the teardown again, and ends that ownership only once the jail's leaf has drained and its leaf and root are removed.
As first built, the first failed attempt spent the handle to the jail and kept nothing of it, so the repeat found no machine, released the Host's ownership and answered a complete cleanup in which nothing was owned; a comment in the code said the Host kept its record, and it did not.
While the jail is unproven the backend refuses another launch in the same process with a resource conflict, and the release of the network lease is tried again with the teardown.
The repeat that succeeds reports its dispositions as complete, where it used to report that nothing was owned.
Its method is the one of the request that is answered, and not of the attempt that failed: forced for a destroy, and graceful then forced for a stop that had to use force.
The process that answers the caller names it, so it also holds for a machine whose host is of an older build.
A cleanup of an Instance this backend holds no machine for now fails as a cleanup failure when the Host Runtime answers that its release of the ownership is incomplete; that answer used to be ignored.
The repeat cannot reap the dead worker, because no handle to it outlives the first attempt, so a zombie can remain until the process that launched it exits.

A machine host does not live for as long as its Instance can be asked about.
It leaves by itself when its guest powers off or its worker dies, which its watcher tells it until it has acted on it (ADR 0090), when nobody has used a machine without `keep_alive` for 30 minutes, when its listener fails, and when the client of its launch is gone before the answer, and it can be killed.
As first built, a host that left with its jail unproven left nothing that said so: the next destroy found no host, looked only at the host's own live cgroup leaf, and answered a complete cleanup of an Instance nobody held.
A host now writes the name of its jail's cgroup leaf beside its socket once the machine is launched, in `crates/soma-local/src/backend/kvm/host/jail_record.rs`, and removes it only when a release of its own proved gone every jail the record names.
A cleanup that finds no host reads that record, kills what the leaf still holds, removes the leaf and the jail root, and answers a cleanup failure, every time it is asked, until nothing is left.
It does so on a graceful cleanup as on a forced one, and once the jail is proven gone it removes the dead socket name the host left (ADR 0108).
The next host of the same Instance does the same before it builds anything, and refuses the launch with a resource conflict over a jail that will not go.
The record holds leaf names, one to a line, and nothing else.
More than one is the jail of a launch that failed and whose teardown was not proven, beside the machine's own.
That includes the jail a host tore down without proof before a launch that then succeeded, such as a prepared worker it dropped.
A host's release reclaims those once its machine is released, rewrites the record with the ones that would not go, and answers a cleanup failure while one is left, so the destroy is asked again and a guest restart is not launched over it.
The machine itself is released by then: the host stays up without a machine, each destroy sent again tries the leftover jails again, and the one that succeeds reports that the host owned no machine.
A release that cannot lock its socket directory, or that reads its own record and finds it not whole or cannot read it, answers a cleanup failure too, where it answered a complete cleanup.
A release by a host whose socket name is no longer its own leaves the record beside that name alone (ADR 0108).
A record names at most four leaves, the ones it already names are kept first, and a write that would name a fifth is refused and logged with the record left as it was: a launch whose record cannot be written is refused as unavailable and its machine released, and the leaves a failed launch left are then only in the log.
The record exists only on this branch, and an unreleased build of it wrote and read exactly one name, so such a build reads a record of several as not whole and fails closed over it.
The cgroup root and the jail root parent come from the reader's own configuration, so a reader that was not configured to build jails, and a record that is not whole leaf names, both answer a cleanup failure.
A record that is not whole stays until an operator removes it or the host machine restarts: the first use of the socket directory in each boot removes the unreadable records and the staged `*.jail-new` files the boots before it left, and marks the directory with a file named `jail-records-of-boot-` and the kernel's boot id so it is done once.
No clock is read for that, and a whole record from an earlier boot is kept and reclaimed as any other.
The boot is in the name of that mark and in nothing else: a record does not state the boot it was written in, although the message of commit `07d13aca` says that it does.
Until then every release of that Instance, a forced one included, fails as a cleanup failure and every launch of it is refused with a resource conflict.
As first built the record was not synced and nothing swept it, so a loss of power could leave an empty record that held its Instance that way for good; an earlier revision of this decision stated the two halves apart and never that outcome.
Only bytes that were read and are not a record count as unreadable there.
A record that could not be opened or read may be whole, so a pass that meets one removes nothing and leaves no mark, and the next use of the directory looks again.
Until a pass completes, the pass of another process can remove a file a host has staged and not yet named, and that host's write is then refused, which fails closed.

A guest restart follows from the same rule.
A machine host whose guest restarted releases the old machine and launches it again in place.
When that release cannot prove gone the machine's jail or another jail the record names, the host no longer launches again over it: the relaunch is refused, the host leaves, and the Instance reads as lost until it is destroyed.

The machine starts again with the workspace it has at that moment, not with the one its first launch named.
As first built the relaunch repeated the first launch's request, so a restored or forked machine, whose request names no volume, came back on an empty disk and its later writes were lost, and a volume detached while the machine ran was attached again.
The host now asks the volume store which volume the Instance owns, requires that it is attached, and opens it through the store, which repairs it as every start does.
A machine launched by a restore, a fork or a resume is not started again at all, whatever its workspace, because its root disk would be lost ([ADR 0090](0090-keep-alive-required-preparation-and-prewarm-revision.md)).
A workspace that was detached is refused, as is a durable one the store does not confirm: no socket is configured, the daemon does not answer, no volume or a detached one is recorded, the volume is still in use or cannot be repaired, or its size class is not the Generation's.
The daemon is given 120 seconds in all to say what the Instance owns and to open the volume, which includes the filesystem check, and an answer that is later counts as none.
The daemon refuses a request that waited 60 seconds for another request's check as `VolumeBusy` ([ADR 0053](0053-durable-data-volume.md)), so on that code the host asks again a second later, for as long as the 120 seconds last.
The code does not say why a volume is busy, so one that something else holds for good keeps the host waiting that long too before the machine is lost, where it was refused at once.
The limit was chosen and not measured: a check of the machine's own volume that takes longer loses the machine and not the volume, also when another request started that check.
A check of another volume no longer counts against it, because the daemon checks volumes independently of each other ([ADR 0053](0053-durable-data-volume.md)).
As first built the first question had 10 seconds of its own and the daemon held its index of all volumes during every check, so a check of another tenant's volume that took longer than that lost the machine of a guest that restarted meanwhile.
The host answers no other request until the restart is over, which is the release of the old machine, this wait and the launch.
A caller waits 120 seconds for an inspect or a destroy, so one sent during a restart is answered after it only when the rest of the restart takes less than that; otherwise the caller is refused and has to ask again.
The limit bounds these two questions only, and with launch ownership on the relaunch still registers with the daemon without a limit.
The host then releases the machine and leaves, and the Instance reads as lost.
The volume keeps its data and the state the store had, and a new start can attach it.
A detach that the guest confirmed and the store did not record is refused too, and so is an attach that the guest confirmed and the store did not record.
A machine that runs on a scratch disk starts again on that same disk.
A launch or a restore that would make a scratch disk is refused as `CapacityExhausted` when the head directory would have less than 1 GiB free, the reserve the volume root keeps too.
As first built nothing was measured there, so launches went on until the writes of running machines failed.
The disk is sparse and its size class is not set aside, so machines that are already running can still fill the head directory together.
A launch that does not stand on a scratch disk removes one that a stopped host of the Instance left, so the presence of the file says what the machine runs on.
A stop or destroy that finds no host removes the scratch disk too, once it is proven that no host and no jail is left; before, the disk of a killed host stayed in the head directory after its Instance was destroyed.
The start of the service removes every scratch disk whose machine is gone, because after a reboot the state root may hold no record that a stop or a destroy could name.
A disk is left alone while its lock is held, while a machine host answers for its Instance, and for two minutes after its last write, after which it is looked at once more.

Limits of the record, stated and not fixed:

- It is written after the launch built the jail, so a host killed between the two leaves a jail with no record.
  The next launch of that Instance kills nothing in a leaf no record names, so it can be refused with a resource conflict until that leaf has emptied or a release has reclaimed it.
- A host that cannot write the record refuses the launch and releases the machine, and a release that fails at that moment leaves a jail with no record.
- A prewarmed jail that no Instance was assigned to has no socket and no record.
- A process that holds its own machine, as `soma run` does, has no socket and writes no record.
- The record's bytes are synced before the rename that names them, so a power loss leaves the name on a whole record or on none.
  The rename is not synced, because no jail outlives a restart of the host machine.
  Every launch that writes a record waits for that sync before it answers, which is every launch of a jailed machine in a machine host.
  The wait was not measured, and a launch time measured before the sync was added excludes it.
  An empty record under the name would otherwise fail every release and every launch of its Instance.
- A machine host started by a build before the record wrote none.
  Where no record is found, the leaf a launch that claimed no prepared worker names after its Instance is looked for all the same, on a host configured to build jails.
  Such a host holds no lock on its leaf either (ADR 0085), so its leaf cannot be told from one whose supervisor is gone.
  A release that finds neither host nor record kills what that leaf holds and removes it, which ends the worker of an older host that is still running.
  Where the live cgroup subtree is configured the host process itself has left or been killed before that; elsewhere it may still run.
  A launch kills nothing there: it removes the leaf and the jail root when the leaf holds no process, and is refused with a resource conflict when the leaf holds one or its state cannot be read.
  This is a trust assumption of the release path: no record and no lock is read as no living owner.
  The leaf of a prepared worker such a host claimed has a name that cannot be derived, so a release that finds neither host nor record still answers complete for it.
- A launch that fails tears its jail down, and a teardown that was not proven is logged to standard error and written to the record before the host leaves.
  The next launch of that Instance is then refused with a resource conflict, and its next release fails, until the jail is reclaimed.
  As first built, the result of that teardown was discarded and the Host's ownership withdrawn all the same.
  The ownership is still withdrawn; the record is what holds the Instance to the jail.
  That needs a host with a socket, so a process that holds its own machine only logs it.
- The fsync of a record cannot be tested without a crash, and no power loss was simulated.

The reclamation above would replace all of this.

## Evidence

`a_destroy_naming_another_instance_is_refused_and_changes_nothing` in `crates/soma-hostd/src/volume/store/tests/takeover.rs` binds a volume, destroys it naming another Instance while attached and while detached, and checks the file, the state and the record count before the bound Instance destroys it.
`a_destroy_for_the_wrong_instance_is_a_typed_conflict_and_not_a_busy_volume` in `crates/soma-api/src/volumes/tests.rs` checks the status and the code.
`a_destroy_for_another_instance_is_a_conflict_that_keeps_the_volume_claimed` in `crates/soma-api/tests/volume_destroy.rs` drives both destroys through the route handler against a test facade that refuses as the daemon does.
It checks that the refused destroy answers `409 VolumeInstanceMismatch` and leaves the volume's tenant claim, and that the bound Instance's destroy answers 200 and ends the claim.
`a_destroy_sent_again_tries_the_teardown_again_and_releases_only_what_it_proved` in the same file as the next test starts from a jail recorded as unproven, through the function the release itself calls, because the first failed attempt needs a real jail handle and so root.
`a_release_names_its_method_for_the_request_that_proved_the_jail_gone` in the same file covers a destroy after an unproven stop, a stop after an unproven destroy, and a stop the worker does not answer.
What the first of them leaves in the way is a file in the jail root, since a plain directory cannot stand in for a cgroup leaf that has not drained.
`a_destroy_that_finds_no_host_reclaims_the_jail_the_host_left_unproven` in `crates/soma-local/src/backend/kvm/lifecycle/resident/unproven_tests.rs` plays a host that recorded its jail, failed its own release and left, then drives the cleanup of an Instance no host answers for: it fails while the jail root cannot be removed and with no jail configuration, and completes once the root is empty.
It also checks that the scratch disk of that machine stays while the cleanup fails and is gone when it completes.
`a_record_that_is_not_whole_proves_nothing` covers a damaged record.
`crates/soma-local/src/backend/kvm/host/tests/records.rs` holds the rest.
`a_record_left_unreadable_by_an_earlier_boot_does_not_hold_its_instance` drives the function a release decides by with two boot names, `an_instance_with_no_record_is_not_settled_while_its_jail_is_left` covers the leaf named after an Instance, and `the_jail_a_failed_launch_left_is_written_down_and_reclaimed` and `only_an_unproven_teardown_is_remembered_for_the_record` cover the functions a failed launch's teardown and the host call, not a teardown with a real jail handle, which needs root and was not run.
`a_release_keeps_the_record_of_a_jail_it_could_not_reclaim` calls the host's release with a record that names the machine's leaf and one more whose root cannot be removed, for a host that holds its socket name and no machine, so the machine's own leaf is one that is already gone.
`a_full_record_is_not_rewritten_without_the_jails_it_names` fills a record and adds a fifth leaf.
`a_record_that_could_not_be_looked_at_is_not_swept` uses a name that resolves to itself for a record that cannot be opened.
`a_launch_does_not_kill_what_a_leaf_no_record_names_holds` uses a directory with a `cgroup.events` file for a leaf, and reads the file a kill would leave there; no process was in it.
Both run without root, so the jail is a directory with a file in it and its cgroup leaf is one that is already gone: no worker was killed and no real leaf drained in either.
`the_ownership_switch_opens_a_backend_on_a_socket_nothing_serves` in `crates/soma-local/src/backend/kvm/opening_tests.rs` opens a backend with a socket that nothing serves: the opening is refused without the switch and succeeds with it off.
`only_the_off_words_of_the_ownership_switch_drop_the_socket` in `crates/soma-local/src/backend/kvm/runtime_tests.rs` checks which values count as off.
`a_machine_starts_again_with_the_volume_the_store_says_it_owns` and `a_detached_volume_is_not_attached_again_by_a_guest_restart` in `crates/soma-local/src/backend/kvm/lifecycle/workspace/restart_tests.rs` ask a real daemon and volume store, over its socket, for the disk of a machine that has nothing behind it.
`a_store_that_stops_answering_does_not_hold_the_host` beside them uses a listener that answers nothing, or only the first question and that late, with a short limit in place of the real one.
`a_busy_volume_is_asked_for_again_until_the_limit` uses the same listener to answer that the volume is busy before each question succeeds, and to say so until a short limit ends; no real check was made to last over 60 seconds.
`a_slow_check_of_one_volume_holds_up_no_request_for_another` in `crates/soma-hostd/src/volume/store/tests/checking.rs` asks the store what one Instance owns, and opens, detaches and destroys its volume, while the check of another volume stands still.
`a_restart_takes_the_volume_of_the_store_and_not_of_the_first_launch` in `crates/soma-local/src/backend/kvm/host/serve/restart.rs` builds what a relaunch passes to the launch, for a request that names no volume and for one that names another.
`only_the_launch_that_names_the_scratch_disk_keeps_what_is_on_it` in `crates/soma-local/src/backend/kvm/scratch_volume.rs` covers a scratch disk that is kept and a stale one that is removed.
`a_restart_is_given_the_scratch_disk_as_the_guest_left_it` in `crates/soma-local/src/backend/kvm/host/serve/restart.rs` drives the host's answer to a guest restart with a stand-in for the launch.
No guest was restarted, so no test shows a machine booting on the disk that was chosen.

No test drives the destroy through the HTTP route against a real daemon.
No create was run with the switch off: the test SOMA#217 names as missing, a backend create that succeeds with the socket set, needs a KVM host and is still to be written.
The opening test reads the two values as arguments, so it does not show that the process environment is read.
Nothing was run on KVM.
