# 0067 - Import a detached workspace for cold recovery

A placement authority can recover a workspace on a host that cannot resume the source CPU state.
It identifies a certified destination Generation, tenant, Instance, and volume before the broker requests an import.
The source checkpoint identity and exact workspace digest come from the encrypted backup receipt.
The original placement must be fenced before reusing its Instance identity.

The host volume service opens the fixed workspace artifact on encrypted storage.
It creates a new private backing with a fresh volume key and atomically publishes it as detached.
Existing volume files and current tenant writes are preserved.
A repeated import of the same receipt and destination returns the existing binding.
A subsequent ordinary cold start owns offline repair, attachment, and guest readiness.

The host protocol admits one bounded workspace import frame on its existing privileged local socket.
The import never trusts source host sidecars or key records.

A trusted operator can import a legacy capture for a cold start when its authenticated receipt binds the workspace digest to the source Instance.
The destination receives an explicitly authorized volume ID.

## What a cold recovery can lose

A checkpoint pauses the machine and does not ask its guest to write out its files first.
A caller can ask for that since ADR 0121.
A restore of the whole checkpoint loses nothing by that, because the unwritten data is in the captured memory.
A cold recovery leaves that memory behind, so it can miss what the guest had written to a file and not yet to its disk.
A program that called `fsync` has that data on the disk.
The kernel starts to write out other data once it is about 30 seconds old.
The agents of earlier Generations let it wait up to an hour on a machine of more than 3 GiB.
The digest in the receipt proves that the workspace is the one that was captured, and says nothing about data that was not in it.
`soma checkpoint-import --cold-workspace` says on standard error, after an import that succeeded, that recent changes may be missing.
A checkpoint can ask the guest to write its files first, and its note says whether that worked ([ADR 0121](0121-hold-the-workload-around-a-checkpoint-and-write-its-files-on-request.md)).
