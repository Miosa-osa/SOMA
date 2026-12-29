# ADR 0053: A durable data volume that outlives its Instance

- Status: Proposed
- Date: 2026-10-12
- Extends: ADR 0002, ADR 0031, ADR 0036 (the "durable storage attaches as a separate volume or not at all" section)

## Context

Customers expect a persistent sandbox to keep its disk across stop and start, `soma-api` restarts and host reboots, as Firecracker sandboxes do.
Today a SOMA Instance keeps nothing: its writable head is an unlinked reflink of the Generation's overlay template, destroyed with the Instance (ADR 0002, ADR 0036), and the Instance registry lives on a 2 GiB tmpfs under `/var/lib/soma/state`, so the control plane reports `persistence: false` and refuses `persistent: true` on SOMA.

ADR 0036 already fixes the shape of any durable storage: a separately named volume with its own device, attach and detach transactions, quota and deletion, owned by the Host Runtime and excluded from every snapshot.
ADR 0031 (accepted, partly implemented) makes `soma-hostd` the owner of every managed Instance and of anything that must outlive the launching process.

Two facts constrain the design.
A snapshot restore brings back the guest's memory, including its cached view of the root overlay, so the root overlay cannot be swapped for a different disk after restore: the guest would believe the old, empty file system is on it (the same class of defect as the Firecracker ext4 warm-slot bug found on 2026-10-12).
A block device that exists in the Generation but was never mounted when the snapshot was captured has no cached state, so it can be bound to any backing file at restore.

## Decision

### Step A: a data volume

1. A new machine-contract revision adds one more virtio-blk device to the Generation, `vdc`, declared in the manifest and present in the captured device state, backed at capture time by a zero-length placeholder.
   Every sized Generation is recaptured once (per CPU class and size) when this ships.
2. At launch of a persistent Instance, `soma-hostd` binds `vdc` to the Instance's volume file instead of the placeholder.
   The guest agent mounts it at launch (after repair, with the launch page) and bind-mounts the persistent paths from it: `/home/sandbox`, `/workspace`, `/var/lib/docker` (so images and containers survive), and `/opt/user`.
   Nothing else is persistent in step A; the root file system stays ephemeral and keeps the ADR 0002 guarantee.
3. A volume is a named sparse ext4 file under a durable directory on the host (the volume root given to `soma-hostd` as `--volumes`, default `/srv/soma/volumes`, one directory for each volume id), created by reflink from the Generation's existing overlay template of the same size class, so creating one costs the same as a head today.
   A sidecar `volume.json` next to it records volume id, owner Instance id, tenant, size class, Generation id and the state `attached | detached | deleting`.
4. Lifecycle, all hostd transactions with write-ahead records, from which a start of the daemon settles what a crash interrupted:
   - A create that did not end is taken back whole when the daemon opens the volume root, before any request is served: the directory first, then the key, then the records it was known by.
     Nothing was given to a machine, so it holds nothing of a tenant, and the next attach creates the volume.
     When something of it cannot be removed, the rest stays until the next start of the daemon tries again: until then an attach of that id can be answered `VolumeBusy`, and a destroy can be answered `Ledger` with a message that names the sidecar, although no sidecar was damaged.
     This runs when the daemon opens the root, which is after it took the lock of its pool ledger and before it takes the lock of its socket.
     A daemon of an older build takes no lock on its ledger, and two daemons with different ledgers exclude nothing, so one that is still creating a volume loses that create to the start of another on the same volume root: stop the running daemon first.
     A volume copied from a checkpoint is published whole and is finished by the repeat of its request instead.
     One whose origin cannot be looked up may be such a copy, so it is kept.
     A copy that was never published is removed at the next start by the lease in its directory, which goes last.
     As first built the lease could go before the disk, and a removal cut short in between left the copy for good; one that an earlier build left so is still not removed, because nothing in it says what it is.
   - A destroy that did not end is finished at the same time.
   - A daemon whose volume root is not on the encrypted data mount answers a destroy of a volume it does not know with `VolumeEncryption`, because the volume may be on the disk that is not mounted.
     Earlier builds answered it as done, and the service then forgot the owner of a volume that was still there.
     The refusal is sent whatever API version the request states, because the old answer was wrong.
     On the mounted root a volume with nothing at its path is gone, and its destroy is answered as done.
     That holds too for one whose directory something other than a destroy removed before the daemon started, and its key file then stays.
     While the root is off the mount, a detach, a read and the question which volume an Instance has still answer that there is none.
     A create or an attach that newly claimed the identity and then fails there therefore forgets the owner of the identity, although a volume on the unmounted disk may be bound to it.
     So does the service's sweep, within minutes, for every ended sandbox whose record is gone ([ADR 0055](0055-release-terminal-machine-records.md)); the owner of the volume itself stays recorded, and its tenant takes the identity again with its next attach unless another tenant named it first.
     The volume's own record still keeps another tenant from attaching it.
     A stop asks the same question and fails when that is refused, so answering `VolumeEncryption` there would fail every stop on a host without the mount; a way for the host to say that it cannot tell is left for an owner to decide.
     The owner of a volume that a fork makes goes with that of its sandbox, so the service forgets it only when the daemon also says that its root is on the mount ([ADR 0055](0055-release-terminal-machine-records.md)).
     A daemon with `SOMA_HOSTD_ENCRYPTED_MOUNT` set does not start while its root is off that mount.
   - A volume whose create ended and whose first repair failed is known to the daemon from then on, so it can be attached again or destroyed without a restart.
   - A volume whose `volume.json` cannot be read, or names another volume, is kept and served to nobody, because nothing else on the host says whose it is.
     The daemon names it on its log when it opens the root, answers `VolumeBusy` to every attach of it, its own tenant's included, before it writes a record, a sidecar or a key, and answers a destroy with `Ledger` and not with success.
     It is served again after an operator restores the sidecar and restarts the daemon.
   - `create` (on persistent Launch), `attach` (Launch or Start), `detach` (guest `sync` and unmount, then the VM is destroyed, then the file is closed), `delete` (explicit, with the sandbox).
   - Stop = clean detach and destroy the VM; Start = restore the sterile snapshot (fast, no cold boot) and attach the same volume.
   - `soma-api` restart: volume files are untouched; running Instances are re-adopted exactly as today.
   - Host reboot: all VMs die; the volume files remain; the registry on tmpfs is gone, so `soma-hostd` rebuilds the set of stopped persistent Instances from the `volume.json` sidecars on start. The control plane marks previously running Instances stopped and the customer starts them.
     Where launch ownership is on and the launch ledger survives the reboot, the daemon releases those Instances when it starts, by the boot each was started in, so the start is not refused ([ADR 0109](0109-hostd-launch-starts-its-worker-and-one-daemon-serves-a-socket-path.md)).
   - An attach is refused when its tenant is not the one the sidecar records, whichever Instance it names.
     The tenant's ownership record of the HTTP service lives in the state directory and does not survive a reboot, so the sidecar is what keeps a volume its tenant's.
     The daemon compares the tenant of an attach only; it finds the volume of a detach, a destroy, a start or a stop by the Instance, and the service's record is what authorizes those.
     The service therefore writes that record only after the daemon accepted the attach: a tenant whose attach is refused, or still in flight, owns nothing and is answered `VolumeMissing` on every other volume route and on a create that names the volume.
     A stop or a destroy of a sandbox leaves a volume alone, and does not name it, when that record is not the caller's.
     An attach that the daemon accepted and whose record could not be written, because the service died or the write failed, is repeated by the tenant.
     Earlier builds wrote the record first, so one killed during an attach could leave a record for a refused tenant; it lasts until the state directory is cleared or the platform acts on the volume.
     The volume's own tenant takes ownership again with its next attach that the daemon does not refuse.
     It takes it as well with one refused as `VolumeFsckFailed` or `VolumeRepairRefused` when the volume then still exists: the daemon looks at the filesystem only after the tenant matched, and a tenant that owned nothing could not destroy a volume too damaged to attach.
     An attach of a volume a machine still holds is refused as `VolumeBusy`, also for the Instance that owns it, before the filesystem is looked at.
     Before, the owner's own attach was answered `VolumeFsckFailed` there, because the check could not take the file's lock.
     The service does not rebuild the records from the sidecars, which would need a request the daemon does not have.
5. The state directory stays on tmpfs in step A. It holds only running-VM records, and a running VM cannot survive a reboot, so persisting it adds cost without adding durability. Stopped Instances are described by their sidecar, not by the tmpfs.
6. A persistent Instance is pinned to its host: the volume is local. Loss of the host is loss of the data until the replication or backup work (not in this ADR). The control plane must show this in the capability text.
7. Encryption at rest: the volume directory is on the host's existing encrypted data volume where one exists (the `miosa-enc` LUKS mount on the Ryzen hosts); host-11 needs the same mount before it hosts persistent sandboxes.
   `SOMA_HOSTD_ENCRYPTED_MOUNT` names the mount, `miosa-enc` when it is not set.
   A daemon started with it set refuses to start while the volume root is not on that mount; without it the daemon starts and refuses the volume operations that need the mount.
   Of mounts stacked on one mount point the newest decides, because it is the one a write reaches; as first built the oldest did.
   A mount made over a parent of the volume root after the volume's own mount is still not seen.
   That mount is all that encrypts a volume: a data key is made for each volume and removed with it, but no volume data is encrypted with it.
   So a destroy unlinks the file and frees its blocks, and removing the key is no proof that the data was erased.
   The host key file gets its name only once it is whole on the disk, so a failed write leaves no short key that refuses every later volume.
   A key file that is there and is not one key long is refused and never replaced.
   A clone or an import whose last record was torn by a failed write writes that record again when it is repeated; as first built every repeat failed.
   A record that cannot be read is an error, and never leaves the record before it to say that the volume is being destroyed.

### Step B: the whole disk (separate follow-up ADR)

The owner target is that the entire disk persists. Two routes, to be decided with measurements:

- B1: a persistent root. The Instance's root overlay head becomes a kept named file; Start is a cold boot of the Generation's kernel and initramfs with that head (no snapshot restore, roughly fifteen times slower than restore). Simple and obviously correct; start is about a second instead of milliseconds.
- B2: a second overlay layered at launch. After restore the agent mounts an overlayfs whose lower is the current root and whose upper is on `vdc`, and runs every command inside that merged root. Start stays a restore; system changes (apt installs, `/etc`, `/usr`) persist in the upper on the volume. Cost: a mount namespace change for every process the agent starts, and interaction with Docker's data root and with `/proc`.

Step A's device and lifecycle work is a prerequisite of both.

## Consequences

- The `filesystem.persist` capability becomes true for SOMA only for the data paths in step A, and is declared with that scope in the Generation manifest, so the control plane can say exactly what is kept.
- The ADR 0002 guarantee is kept: the overlay still holds no tenant state across Instances; the volume is a distinct, named, owned object.
- All Generations are recaptured once for the extra device; the preflight in `scripts/check-candidate-devices.sh` is updated for the new device list.
- Snapshots never include the volume (the device holds the placeholder at capture), so a restored Generation cannot carry another tenant's data.

## Evidence for the later rules

The authors of the changes reported these tests as passing over ordinary directories.

- `a_destroy_off_the_data_mount_is_refused_and_not_answered_as_done` covers the destroy of a volume the daemon does not find.
- `opening_keeps_an_unfinished_volume_whose_origin_cannot_be_looked_up` covers the undo at the start.

## Open points (to settle in review)

- Quota and the enforcement point for volume size classes (reuse the 10/20/40 GiB classes).
- Whether `vdc` is also offered, empty, to non-persistent Instances for scratch use (no: keep the default device set small).
- Backup and cross-host replication for persistent volumes (follow-up).
- Billing metering of volume bytes for stopped Instances (control plane).

## Sealed KVM worker handoff

The machine host opens the volume certified by the existing volume store and passes the file as the sealed descriptor role `data-volume`.
The worker receives no host path or directory handle.
A `launch_volume` worker request carries the Generation's declared volume size in bytes and uses the existing launch fields for the rest of the machine shape.
Ordinary launches keep their existing encoding.
A volume launch must hold the matching descriptor and a snapshot with the matching volume slot.
Older workers reject both the new role and the new request.
Resident checkpoint capture and recovery continue to refuse launches with attached volumes.

The guest first mounts the workspace volume after receiving launch authority, so the capture never mounts a placeholder and an accepted launch cannot quietly use ephemeral workspace paths.
It invalidates block cache left by early device probes, validates the ext4 superblock, and mounts the persistent paths before reporting readiness.

A start after Stop keeps the same Instance and requires the stopped record's owner, Generation, and shape.
Its launch fingerprint also binds the certified volume ID.
A host-local launch lease covers admission and is transferred to the hosted worker until launch settles.
This prevents a retry from reaping a worker that is still starting and lets an exact retry recover an interrupted launch.

The sealed worker holds an exclusive lock on the volume inode until it closes the device.
Offline filesystem repair acquires the same lock and refuses a volume held by a live worker.

### Volumes are checked independently of each other

The daemon holds one index of all its volumes, and does not hold it while `mkfs.ext4` or `e2fsck` runs.
It marks the volume and the Instance the tool runs for, and every other request that names either waits until the tool has ended: an attach, a detach, a destroy, an open, a recovery and a read alike.
It waits at most 60 seconds, and is then answered `VolumeBusy` and has changed nothing in the store, so it can be sent again.
Neither tool has a deadline, because an `e2fsck` stopped half way through a repair can leave the filesystem worse than it found it.
A guest can ask `e2fsck` to sleep for days with the ext4 feature `mmp` on its own volume, so a volume that carries this feature is refused before the tool runs.
The guest's journal can set the same feature while `e2fsck` replays it, so the daemon also reads the feature while the tool runs, and ends the tool when it appears: it is then asleep and has not begun to repair.
A tool that never ends therefore keeps its volume busy, and the connection of the request it runs for, until it is ended by hand; a hung `mkfs.ext4` keeps every create and every copy of a saved disk on the host busy as well.
As first built the waits had no limit either, so each request that met such a tool kept its connection, also after its client had left.
The HTTP service lets one attach or destroy of a volume at a time through to the daemon, also between two services on the same state root, until the daemon has answered it.
The next one waits there for at most 60 seconds too, and is then answered `VolumeBusy` without having reached the daemon; as first built it waited without a limit and kept a connection and one of the service's bounded engine clients.
The two limits follow each other, so such a request can take 120 seconds before it is refused, and one that creates a volume 60 more.
The first request itself has no limit, because it waits for its own tool.
A request for another volume of another Instance does not wait, with one exception: attaches create volumes one at a time.
A create holds that turn from the reading of the volume root's free space until its `mkfs.ext4` has ended, so the next create measures what the one before it left.
Creates that ran together would all be admitted on the same free bytes and could use up the reserve that existing volumes grow into.
An attach that creates a volume therefore waits for the creates before it, at most 60 seconds as well, and a request that names its volume or its Instance waits with it.
A clone, an import and the staging of a restore copy a saved disk to the volume root, and are admitted under the same reserve.
Each takes the same turn to measure the room, for the data the saved disk holds in whole 64 KiB blocks, and is refused with the capacity code of the daemon when the root would be below its reserve after it.
It gives the turn back before it copies, because a copy can take minutes, and the bytes it was admitted for are taken off the free space of every later measurement until it has ended.
What it has written meanwhile counts twice, so a second copy or a create can be refused although it would just have fitted, and is admitted once the first has ended.
The free space the daemon reports to a placer is less those bytes too.
A restore or a fork refused for want of room fails with the backend failure `CapacityExhausted`, and one refused as `VolumeBusy` with the backend failure `VolumeBusy`, which is new.
On the loopback listener the first is `503 capacity_exhausted`, a code that API versions before 1.18 already had for a full host.
The second is `409 VolumeBusy`, the code of the volume routes, and is sent only to a request that states API 1.18 or later, through the mechanism [ADR 0091](0091-unfinished-operations-answer-operation-in-progress.md) describes; every other request keeps `503 backend_unavailable`.
Both are retryable.
A request to the runner states no API version, so a restore or a fork there is answered `503 capacity_exhausted` by a full store and keeps `503 backend_unavailable`, which is not retryable, for a busy one.
The daemon gives the one code for every way a volume can be in use, also for those that last, such as a destination that already owns a volume, so a caller bounds its retries.
The command that imports the workspace of a backup without its machine, `soma checkpoint-import --cold-workspace`, says whether the store was full or busy and exits with 76.
The identical import can be sent again once a full store has room.
It blames the receipt, with exit status 69, only for a disk that is not the one the receipt names and for an operation or a destination already used for another import.
Every other code of the daemon, a storage failure among them, exits with 74 as a failure of the host; as first built those blamed the receipt as well.
For the busy code it names both causes, a busy store and a destination that already owns a volume, because a repeat gets past the second only once that volume is gone.
The store looks for that volume before it copies the disk and again after, so such an import is normally refused without a copy.
A clone or the staging of a restore can still be refused as busy after its copy, when the second turn is not given in time.
As first built SOMA read neither code of the daemon there: a restore and a fork were answered with the `backend_unavailable` that is not retryable, and the import exited with 69 and blamed the receipt.
As first built these three copies were not measured at all, and one could take the root below the reserve.
The `e2fsck` after a create is outside that turn, and an attach of a volume that exists never waits for a create of another one.
As first built the index was held during both tools, so a check of one tenant's volume held up every volume request of the host.
Checks of different volumes now run at the same time, and nothing but the daemon's limit of 1024 connections bounds how many; what that costs a host under many attaches at once was not measured.

`e2fsck` holds the volume's lock itself while it runs.
When the daemon dies during a check and the tool does not, the volume stays locked, and the next daemon answers `VolumeBusy` to an attach, an open, a detach and a destroy of it until the tool has ended.
Before, the lock ended with the daemon, and the next one could check the volume a second time or give it to a machine while the first check still wrote to it.
A live attach of a volume whose file is locked is refused as `VolumeBusy` too, where it was refused as `VolumeFsckFailed`.

`nothing_reads_or_changes_a_volume_while_it_is_checked` in `crates/soma-hostd/src/volume/store/tests/checking.rs` holds a check open and sends a read, an attach, a detach and a destroy.
`a_create_measures_the_room_only_after_the_create_before_it_has_used_its_part` in the same file holds a create open and sends a second one, with a stub in place of `mkfs.ext4`; no root was filled up to its reserve.
`a_request_that_waited_too_long_for_a_tool_is_refused_as_busy_and_the_tool_goes_on` in the same file shortens the wait and holds a stubbed check and a stubbed create open past it; no real tool was made to hang.
`a_change_that_waited_too_long_for_another_is_refused_as_busy` in `crates/soma-api/src/handler/volumes.rs` and `a_volume_another_service_keeps_is_given_up_on_and_left_free_here` in `crates/soma-api/src/owners/tests.rs` do the same for the wait in the service, within one process and by the lock file.
`a_copy_is_admitted_on_what_the_copies_under_way_leave_and_holds_up_no_create` in `crates/soma-hostd/src/volume/store/tests/capacity.rs` covers the bytes set aside for a copy, and `verified_cold_import_is_detached_durable_and_cannot_overwrite_later_data` in `crates/soma-hostd/src/volume/store/checkpoint/import/tests.rs` starts with the refusal of one and ends with the refusal of a destination that already owns a volume, before a copy; the clone and the restore take the same step and have no such test of their own.
`a_copy_the_store_refuses_says_whether_the_host_is_full_or_busy` in `crates/soma-local/src/backend/kvm/jailed_volume/tests.rs` answers a clone and a restore with those codes from a stand-in for the daemon, and `a_full_or_busy_store_is_told_from_a_refused_receipt` in `crates/soma-local/src/backend/kvm/checkpoint/workspace_import.rs` covers the import.
`a_volume_stays_locked_while_its_tool_outlives_this_process` in `crates/soma-hostd/src/volume/tool.rs` uses a shell script in place of `e2fsck`; no daemon was killed during a real check.
The daemon also starts no tool while it takes or gives back a volume's lock, because a child that is being started holds a copy of every open file; no test provokes that moment.
Nothing was run on KVM.
