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
Nothing is left to protect, and a replay after a lost answer must still succeed.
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
The repeat that succeeds reports its dispositions as complete, with the method forced, or graceful then forced when the guest had been asked to leave, where it used to report that nothing was owned.
A cleanup of an Instance this backend holds no machine for now fails as a cleanup failure when the Host Runtime answers that its release of the ownership is incomplete; that answer used to be ignored.
The repeat cannot reap the dead worker, because no handle to it outlives the first attempt, so a zombie can remain until the process that launched it exits.

A machine host does not live for as long as its Instance can be asked about.
It leaves by itself when its guest powers off or its worker dies, when nobody has used a machine without `keep_alive` for 30 minutes, when its listener fails, and when the client of its launch is gone before the answer, and it can be killed.
As first built, a host that left with its jail unproven left nothing that said so: the next destroy found no host, looked only at the host's own live cgroup leaf, and answered a complete cleanup of an Instance nobody held.
A host now writes the name of its jail's cgroup leaf beside its socket once the machine is launched, in `crates/soma-local/src/backend/kvm/host/jail_record.rs`, and removes it only when a release of its own proved the jail gone.
A cleanup that finds no host reads that record, kills what the leaf still holds, removes the leaf and the jail root, and answers a cleanup failure, every time it is asked, until nothing is left.
It does so on a graceful cleanup as on a forced one, and once the jail is proven gone it removes the dead socket name the host left (ADR 0108).
The next host of the same Instance does the same before it builds anything, and refuses the launch with a resource conflict over a jail that will not go.
The record holds the leaf's name and nothing else.
The cgroup root and the jail root parent come from the reader's own configuration, so a reader that was not configured to build jails, and a record that is not one whole leaf name, both answer a cleanup failure until an operator removes the record.

A guest restart follows from the same rule.
A machine host whose guest restarted releases the old machine and launches it again in place.
When that release cannot prove the jail gone, the host no longer launches again over it: the relaunch is refused, the host leaves, and the Instance reads as lost until it is destroyed.

Limits of the record, stated and not fixed:

- It is written after the launch built the jail, so a host killed between the two leaves a jail with no record.
- A host that cannot write the record refuses the launch and releases the machine, and a release that fails at that moment leaves a jail with no record.
- A prewarmed jail that no Instance was assigned to has no socket and no record.
- A process that holds its own machine, as `soma run` does, has no socket and writes no record.
- The record is not synced, because no jail outlives a restart of the host machine.

The reclamation above would replace all of this.

## Evidence

`a_destroy_naming_another_instance_is_refused_and_changes_nothing` in `crates/soma-hostd/src/volume/store/tests/takeover.rs` binds a volume, destroys it naming another Instance while attached and while detached, and checks the file, the state and the record count before the bound Instance destroys it.
`a_destroy_for_the_wrong_instance_is_a_typed_conflict_and_not_a_busy_volume` in `crates/soma-api/src/volumes/tests.rs` checks the status and the code.
`a_destroy_for_another_instance_is_a_conflict_that_keeps_the_volume_claimed` in `crates/soma-api/tests/volume_destroy.rs` drives both destroys through the route handler against a test facade that refuses as the daemon does.
It checks that the refused destroy answers `409 VolumeInstanceMismatch` and leaves the volume's tenant claim, and that the bound Instance's destroy answers 200 and ends the claim.
`a_destroy_sent_again_tries_the_teardown_again_and_releases_only_what_it_proved` in the same file as the next test starts from a jail recorded as unproven, through the function the release itself calls, because the first failed attempt needs a real jail handle and so root.
What it leaves in the way is a file in the jail root, since a plain directory cannot stand in for a cgroup leaf that has not drained.
`a_destroy_that_finds_no_host_reclaims_the_jail_the_host_left_unproven` in `crates/soma-local/src/backend/kvm/lifecycle/resident/unproven_tests.rs` plays a host that recorded its jail, failed its own release and left, then drives the cleanup of an Instance no host answers for: it fails while the jail root cannot be removed and with no jail configuration, and completes once the root is empty.
`a_record_that_is_not_whole_proves_nothing` covers a damaged record.
Both run without root, so the jail is a directory with a file in it and its cgroup leaf is one that is already gone: no worker was killed and no real leaf drained in either.
`the_ownership_switch_opens_a_backend_on_a_socket_nothing_serves` in `crates/soma-local/src/backend/kvm/opening_tests.rs` opens a backend with a socket that nothing serves: the opening is refused without the switch and succeeds with it off.
`only_the_off_words_of_the_ownership_switch_drop_the_socket` in `crates/soma-local/src/backend/kvm/runtime_tests.rs` checks which values count as off.

No test drives the destroy through the HTTP route against a real daemon.
No create was run with the switch off: the test SOMA#217 names as missing, a backend create that succeeds with the socket set, needs a KVM host and is still to be written.
The opening test reads the two values as arguments, so it does not show that the process environment is read.
Nothing was run on KVM.
