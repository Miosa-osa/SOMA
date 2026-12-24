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
A repeated destroy, which finds no machine in the process, is what ends that ownership today, and the reclamation above would replace it.

## Evidence

`a_destroy_naming_another_instance_is_refused_and_changes_nothing` in `crates/soma-hostd/src/volume/store/tests/takeover.rs` binds a volume, destroys it naming another Instance while attached and while detached, and checks the file, the state and the record count before the bound Instance destroys it.
`a_destroy_for_the_wrong_instance_is_a_typed_conflict_and_not_a_busy_volume` in `crates/soma-api/src/volumes/tests.rs` checks the status and the code.
`a_destroy_for_another_instance_is_a_conflict_that_keeps_the_volume_claimed` in `crates/soma-api/tests/volume_destroy.rs` drives both destroys through the route handler against a test facade that refuses as the daemon does.
It checks that the refused destroy answers `409 VolumeInstanceMismatch` and leaves the volume's tenant claim, and that the bound Instance's destroy answers 200 and ends the claim.
`the_ownership_switch_opens_a_backend_on_a_socket_nothing_serves` in `crates/soma-local/src/backend/kvm/opening_tests.rs` opens a backend with a socket that nothing serves: the opening is refused without the switch and succeeds with it off.
`only_the_off_words_of_the_ownership_switch_drop_the_socket` in `crates/soma-local/src/backend/kvm/runtime_tests.rs` checks which values count as off.

No test drives the destroy through the HTTP route against a real daemon.
No create was run with the switch off: the test SOMA#217 names as missing, a backend create that succeeds with the socket set, needs a KVM host and is still to be written.
The opening test reads the two values as arguments, so it does not show that the process environment is read.
Nothing was run on KVM.
