# 0079 - Attested checkpoint volume clones

Status: Accepted for implementation

## Context

ADR 0069 allowed a trusted broker to vouch for immutable checkpoint memory, the Generation root, and a private overlay head freshly cloned from an attested saved overlay.
It left durable volumes always hashed on every resident restore and fork because a running guest can write its durable volume.
That forced every local wake or fork of a multi-gigabyte durable workspace to pay two full disk reads and SHA-256 passes: once in `soma-hostd` during workspace staging or checkpoint cloning, and a second time inside the jailed `soma-vmm` worker before VM startup.

A checkpoint's published `volume.raw` is immutable once sealed inside the broker-owned `0700` checkpoint directory, just like `memory.raw` and `overlay.raw`.
During a checkpoint restore or fork, the guest never mounts `volume.raw` directly and never mounts an active mutable workspace unverified.
Instead, `soma-hostd` (for durable workspaces) or the broker (for ephemeral scratch volumes) materializes a fresh private clone from `volume.raw`, and the broker acquires an exclusive file lock on that clone before handing the descriptor to the jailed worker.

## Decision

Extend ADR 0069's stamp-based attestation to locally published checkpoint volumes and freshly materialized restore clones, while keeping all cross-host, unattested, tampered, and non-XFS/non-ext4 paths hashed in full.

### Publication record (`volume.attest`)

When `soma-local` publishes a checkpoint locally on XFS or ext4, it records `volume.attest` beside `memory.attest` and `overlay.attest` inside the same shared 50 ms settle.
Cross-host imported bundles still forbid all `*.attest` and `*.attest.tmp` sidecars during import validation, so imported checkpoints never carry a `volume.attest`.

### Copy-on-write staging and creation-time stage attestation

During `WorkspaceRestoreStage` and `VolumeCloneCheckpoint`, `soma-hostd` checks whether the checkpoint directory holds a private `0600` `volume.attest` on XFS or ext4 that vouches for `volume.raw`'s current kernel stamp, length, and expected digest.
When it does, `soma-hostd` attempts Linux `FICLONE` from `volume.raw` into the fresh private staging file, re-checks that `volume.raw`'s stamp did not move during the clone, syncs the staged file, and records the staged file's own creation-time stamp in `<stage_dir>/volume.attest`.
If `FICLONE` reports an unsupported or cross-device errno (`EOPNOTSUPP`, `EXDEV`, `EINVAL`, `EISDIR`, `EBADF`, `ENOTTY`), `soma-hostd` falls back to sparse block copying with full SHA-256 verification.
Real I/O or out-of-space faults fail closed.
For any unattested, cross-host, tampered, or non-XFS/non-ext4 archive, `soma-hostd` runs full sparse copy and SHA-256 verification and writes no `volume.attest`.

### Restore vouching and retry safety

A staged workspace directory can survive a crashed restore attempt whose guest already wrote to `volume.img`.
Before sending `artifact_attestation volume <digest> <stamp>` to the jailed worker, `soma-local` opens the staged `volume.img` under an exclusive file lock and verifies both:

1. the local checkpoint `volume.raw` still matches its publication `volume.attest` on XFS or ext4, and
2. `<stage_dir>/volume.attest` still vouches for the locked `volume.img`'s exact current kernel stamp, size, and digest.

Any guest write from a prior interrupted attempt or any out-of-band modification moves `volume.img`'s change time, invalidating `<stage_dir>/volume.attest` and forcing the jailed worker to run full SHA-256 verification and fail closed on mismatch.
For an ephemeral scratch volume cloned directly by `soma-local` into a newly created inode under a broker-owned `0700` `scratch-volumes` directory, `soma-local` vouches for the clone using the same rule as a private overlay head.

### Transport and compatibility

`AttestedArtifact` adds `Volume` (`"volume"`), and `RestoreAttestations` adds `volume: Option<ArtifactAttestation>`.
`soma-kvm` passes `attestations.volume` into `verify_disk` for `Slot::Volume`, skipping the read only when the descriptor's current kernel stamp, length, and manifest digest all match.
An older worker that predates the `"volume"` token rejects that single packet, and recovery proceeds by hashing the volume as before.

## Consequences

Local wakes and forks of unchanged durable volumes on XFS with `reflink=1` skip both the userspace disk copy in `soma-hostd` and the full volume SHA-256 pass in `soma-vmm`.
Cross-host imports, tampered archives, crashed dirty retries, direct unattested restores, and non-XFS/non-ext4 filesystems continue to run full cryptographic verification and fail closed on any mismatch.
