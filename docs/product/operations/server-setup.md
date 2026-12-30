# Setting up SOMA on a server

This is the short path from a fresh Ubuntu host to a running development sandbox.
The operator or agent has SSH access and drives the result through the `soma` command line.
The current result is one cold-booted sandbox at a time, not a production service.

## Where this fits

SOMA is three layers, and this document exposes only the development form of the first layer:

1. **The machine engine**, linked into the command line and hosted API paths.
   The hosted API uses one dedicated machine-host process per sandbox.
2. **The prepared host pool**, which can restore one stopped identity-free VM and create one private disk per API slot before accepting traffic.
   Matching launches assign fresh authority and resume those machines, while nonmatching requests fall back honestly to on-demand restore.
3. **The fleet control plane**, which places and admits sandboxes across many hosts. Designed.

This runbook stands up the development floor.
A production host also needs a certified host profile covering its host class, operating system, kernel, CPU, storage, network, SOMA build, isolation, cleanup, and performance evidence.
The support levels and full prerequisite contract are in [deployment portability](deployment-portability.md).

## Step 0: the server must be able to host a virtual machine

SOMA runs a real virtual machine per sandbox, so the host must expose Linux KVM.
The setup script checks the development prerequisites it can verify locally:

- **Linux on x86_64.** Ubuntu 24.04 is the tested target.
- **KVM** and the required CPU virtualization features.
  On bare metal this is normal; on a cloud VM it requires nested virtualization enabled by the provider.
- **cgroup v2** and kernel seccomp support.
- **A writable SOMA work root** for filesystem tools, prepared entries, and private heads.
- **sudo** to install packages and provision storage, and **network egress** to GitHub and a container registry.

After setup and a new login shell, run the KVM probe through the binary built in Step 3:

```sh
./target/release/soma --backend kvm doctor --strict
```

A passing strict doctor result proves the current KVM API probe only.
It does not prove cgroup containment, a VMM jail, private networking, storage cleanup, capacity admission, or production readiness.

**Recommended: an XFS filesystem with reflink** (`xfs_info <mountpoint> | grep reflink=1`).

Prepared artifacts and private heads for the fast profile must be on the same reflink-enabled XFS device.
Prove that invariant before starting the API:

```sh
scripts/check-fast-storage.sh /srv/soma/prepared /srv/soma/heads
```

The check creates and removes only a private 1 MiB sparse probe and its reflink clone.
It fails when the directories are on different devices, the filesystem is not XFS, or `FICLONE` is unavailable.
Writable sandbox disks are then near free to create, which is what makes running many sandboxes cheap.
Without it each sandbox copies its disk instead, which still works but costs time and space.

Run every step below in order.

## Step 1: obtain the repository

Clone the repository with your own GitHub access.
If the target host has no GitHub credential, transfer a bundle made on a trusted machine:

```sh
# on a trusted machine with access
git fetch origin
git switch main
git merge --ff-only origin/main
git bundle create soma.bundle main           # bundle a real local branch
git bundle verify soma.bundle                # should report a complete history

# on the Ubuntu host
git clone -b main soma.bundle SOMA
cd SOMA
```

Bundle a real branch.
A bundle made directly from a remote-tracking ref such as `origin/main` carries the objects but no branch a clone can check out, so the clone succeeds and leaves an empty working tree.

No setup script contains or requests a repository credential.

## Step 2: prepare the host

```sh
./scripts/setup-host.sh
```

This installs host dependencies, enables Docker, adds the operator to the `kvm` and `docker` groups, installs the pinned Rust toolchain, and installs the guest-agent target.
It also provisions `/srv/soma/fs-tools`, `/srv/soma/prepared`, and `/srv/soma/heads` for the operator.
Required readiness failures make the script exit nonzero.
Open a new login shell afterward so group changes take effect, then return to the repository.

For latency qualification, every host in one cohort must use the same CPU frequency policy.
The east-host campaign found that mixing AMD P-state `powersave` and `performance` governors materially increased burst tail variance even when every host already selected the `performance` energy preference.
Record both `scaling_governor` and `energy_performance_preference` for every host, and normalize them before accepting benchmark evidence.

## Step 3: build SOMA

```sh
./scripts/build-soma.sh
```

This builds the three artifacts, the `soma` command line, the static guest agent, and the pinned guest kernel (about 60 seconds of compile), and prints the path and digest of each.

## The short path: one command

Steps 4 to 6 below are the manual sequence, and every step in it is a place to fail. Three of them
fail silently: a Candidate compiled but never captured cold boots instead of restoring, at about
fifteen times the time and with no error; a launch at a shape the snapshot was not captured at is
refused before a machine exists; and a store prepared against an older wire contract cannot launch
at all. None of the three says so.

`scripts/reproduce.sh` does the whole sequence, checks each precondition before it can fail
silently, and ends with a measured result:

```sh
./scripts/reproduce.sh --memory-mib 1024 --storage-mib 4096 --samples 25 \
    --expect v22 node:22 -- /usr/local/bin/node --version
```

It builds the workspace, the guest agent and both tools, compiles the image into a Generation,
captures its snapshot, verifies that the prepared store answers the shape and the wire contract of
the checkout in front of it, and then measures launches and prints percentiles and per-stage
medians. It refuses, naming the cause and the fix, when the kernel link dangles, `cargo` is off the
non-interactive PATH, the store is stale, the shape does not match, or the snapshot is missing.

Read the rest of this document to understand what it is doing, or when a step needs to be run on
its own.

## Step 4: build the pinned filesystem tools

```sh
./scripts/build-fs-tools.sh /srv/soma/fs-tools
```

The compiler accepts erofs-utils 1.9.4 and e2fsprogs 1.47.0 for this profile.
This script builds both from digest-verified source inside the pinned builder image instead of symlinking mutable host tools.

## Step 5: build your first Candidates

A **Candidate** is an OCI-derived machine image compiled with the pinned kernel and guest agent.
It becomes a production **Generation** only after snapshot installation, certification, and promotion.
Those library gates are implemented, but this setup flow still prepares only a development Candidate and does not yet run the live capture-and-promotion workflow.
The current development path can explicitly opt into booting the Candidate from the prepared store.

Prepare a small shell image and a Node runtime image:

```sh
# the empty sandbox: busybox, a shell and nothing else, a blank slate
./scripts/prepare-generation.sh busybox:stable-musl /srv/soma/prepared /srv/soma/fs-tools

# the standard template: node, a runtime ready to use
./scripts/prepare-generation.sh node:22 /srv/soma/prepared /srv/soma/fs-tools
```

Each call exports the image to an OCI layout, compiles the Candidate in a private staging directory, and atomically publishes one new prepared-store entry.
Without a shape the entry is built at 1024 MiB of memory and a 4096 MiB writable layer.
The writable size must be a class the shape's compiler profile admits: one vCPU up to 3072 MiB is profile version 1, which admits 256, 1024, and 4096 MiB.
The script asks before it exports anything, and stops naming the admitted sizes when the size is not one of them.
The tool refuses to overwrite an existing entry.
References are keyed by their SHA-256 digest so distinct registry references cannot collide through filename normalization.

## Step 6: run your first sandboxes

Point the writable disks at the reflink filesystem, then boot each template and run a command inside a fresh VM.
Start with the empty one, then the runtime:

```sh
export SOMA_GENERATION_STORE=/srv/soma/prepared
export SOMA_HEAD_DIR=/srv/soma/heads              # on the XFS reflink volume

# the empty sandbox: prove it boots and runs a command
./target/release/soma --backend kvm run --storage-mib 4096 busybox:stable-musl -- /bin/busybox uname -a

# the node sandbox: a real runtime, running inside the VM
./target/release/soma --backend kvm run --storage-mib 4096 node:22 -- /usr/local/bin/node --version
```

A run asks for the shape the entry was built at; `--storage-mib 4096` is stated because the command line's own default is 10240 MiB, which the entry was not built at.

To serve the prepared hosted path, select the exact Generation and memory class before starting the API:

```sh
export SOMA_PREWARM_REFERENCE=node:22
export SOMA_PREWARM_MEMORY_MIB=1024
./target/release/soma-api --listen 127.0.0.1:18787 --workers 64
```

The listener opens only after all 64 child processes have restored a stopped identity-free VM and created a unique unlinked private disk.
The worker count is both the HTTP concurrency bound and the prepared-slot target.
Size it from admitted host capacity rather than copying the qualification value.

A set of prewarm targets given to `PUT /v1/prewarm` replaces these two settings.
It is kept in the state root and, when `SOMA_HEAD_DIR` is set, under `prewarm/` in that directory, so it outlives a reboot that empties a memory-backed state root.

The Node command prints the version contained in the current `node:22` image.
Because `node:22` is mutable, do not expect one exact patch version unless the image is pinned by digest.
Successful output proves this development path reached guest command execution.
It does not independently certify the host, Candidate, cleanup, jail, networking, or production readiness.

The preparation command first publishes a non-launchable Candidate.
On Linux x86_64, `capture_snapshot` installs the captured objects, runs certification, promotes the exact Candidate into a ready Generation, and publishes `generation.id` last.
It boots the image in the same jail as a sandbox, by `SOMA_JAIL_CGROUP_ROOT`, `SOMA_JAIL_ROOT_PARENT` and `SOMA_VMM_BINARY`, and refuses when one of them is missing or that jail cannot be built.
`soma-api` hands these settings to the tool.
Export them yourself, as the service has them, before you run the tool, `scripts/publish-template-generation.sh`, `scripts/desktop-generation.sh` or `scripts/capture-sized-generation.sh` by hand.
Set `SOMA_CAPTURE_JAIL` to `0`, `off` or `false` to capture without the jail, which a host that does not jail its sandboxes needs for a capture by hand.
The public KVM resolver refuses Candidate-only entries and independently re-verifies the ready Generation and every bound artifact before machine creation.
There is no environment-variable bypass for Candidate launch.

## The public runner's network defaults

A `--runner-config` gives its default shape the public internet unless `launch.public_egress` is `false`, and a `launch.large` block does the same unless its own `public_egress` is `false`.
`launch.allow_unrestricted_egress` is off unless it is set.
A host that cannot give one of those networks, such as a KVM host with no egress broker, refuses to start with exit status 78 and names the key, for example `soma-api: launch.public_egress gives the runner's machines a network this host cannot serve`.
Set that key to `false` on an isolated host, or configure the broker.

## The public runner's descriptor limit

A runner on Linux raises its soft descriptor limit to the hard limit when it starts.
Allow a hard limit well above `max_connections` plus 1024 for each configured peer, because its machines, tunnels and files need descriptors as well.
A runner whose limit is below what those connections alone may need writes a warning and starts ([ADR 0112](../../engineering/adr/0112-runner-streams-journal-feed-and-intake-bounds.md)).

## The suspension store's key and disk

A suspended sandbox is sealed under `<state root>/suspensions` with a host key that `soma-api` makes on first use.
The key is `<state root>/suspensions.key`, so a backup of the whole state root holds what opens the Suspensions in it.
Set `SOMA_SUSPENSION_KEY_FILE` to an absolute path outside the state root to keep it elsewhere, for the service and for every `soma` command on that state root, and have the disk it is on mounted before the service starts.
The file has to belong to root or to the user the service runs as, and its group and others may have no permission on it, as in mode `0600`; otherwise every suspension is refused and the sandbox runs on.
Suspensions sealed under the key in either of the former places can still be resumed, and so can those sealed under a key whose file has other permissions.
Set `SOMA_SUSPENSION_ENCRYPTED_MOUNT` to the name of a device mapping, such as `data` for `/dev/mapper/data`, to refuse suspensions and resumes while the store is not on it.
Without it nothing checks the disk, and a suspension on a plain disk writes the guest's memory there in the clear before it is sealed.
The store has to be on a permanent disk: in a state root in memory a reboot destroys every suspended sandbox, and the service writes a warning to its log at each suspension there.
Start the service only after the host's clock is synchronised, because a clock that is far ahead expires Suspensions early.
No Suspension is destroyed by the clock in the first ten minutes after a boot.
After that an expired Suspension is kept for one more hour and is destroyed only when the clock still says then that it expired, so a clock that is set right within the hour costs nothing.
In that hour it cannot be resumed while the clock says that it expired, it still takes its room on the disk, and it still keeps its Generation from being pruned.
The hour begins at the first sweep that finds it expired, which runs every ten minutes, and begins again after a reboot of the host.
Set `SOMA_SUSPENSION_EXPIRY_GRACE` to `0`, `off` or `false` for the service to have expired Suspensions destroyed at the next sweep instead.
The deadlines of running sandboxes do not depend on that: a restart of the service on the same boot counts the time that has passed, whatever the wall clock was set to.
The exception is a sandbox whose lifetime entry an earlier build wrote: its deadlines follow the wall clock until its timeout is next set, which writes the entry again.
A restart does not write it again, so do not set the clock, whether the service runs or not, until every such sandbox has ended or had its timeout set under the new build.
A host without `/proc` keeps every deadline by the wall clock.
A Suspension resumes only while the host reports the processor and the features it reported at the suspension, which are the `flags` line and the identity lines of `/proc/cpuinfo`.
A kernel or microcode update can change that line, and so can a boot parameter that turns a feature off; every Suspension taken before is then answered `409 suspension_other_host`.
Resume or discard the Suspensions that matter before such an update, or compare the line before and after it.
One that is refused is kept until it expires, and resumes again when the host is started with the earlier kernel and microcode.
[ADR 0034](../../engineering/adr/0034-per-sandbox-state-and-suspension.md) says what is checked and what a rollback does.

## Paused sandboxes and a reboot

A sandbox that is paused by a checkpoint and a stop is resumed from its checkpoint and its record.
The checkpoint is in `SOMA_CHECKPOINT_DIR`, and the record is in the state root, which may be in memory.
`soma-api` therefore keeps a copy of the record of each such sandbox in `.discarded-records` in the checkpoint directory, and puts it back after a reboot.
Leave that directory alone; without it these sandboxes cannot be resumed after a reboot.
The copy is bound to the host's `/etc/machine-id` and to the path of the state root, so keep both over a reboot.
Set `SOMA_KEEP_PAUSED_RECORDS=0` to turn this off, for the service and for every `soma` command on that state root.
Before a rollback to a build that does not have it, start this build once with that setting: an older build refuses the record of a sandbox that is kept this way.
[ADR 0120](../../engineering/adr/0120-paused-sandboxes-outlive-a-reboot-and-capture-runs-in-the-jail.md) states the rules.

## Generations that must be rebuilt to take a volume

A Generation takes a data volume only if it declared the volume device when it was built, and that declaration is part of its identity, so it cannot be added to an existing Generation.
`scripts/prepare-generation.sh` now declares it for every shape unless `SOMA_PREPARE_PERSISTENCE=0` is set.
A Generation built before that default without `SOMA_PREPARE_PERSISTENCE=1` has no volume device: these are the ones built under compiler policy 1, 2 or 3, and every large fixed-memory one built under policy 5 or later.
A create that names a volume against one of them is refused.
Rebuild each under a new reference with `scripts/prepare-generation.sh`, capture it again, and move callers to the new reference before releasing the old one.
A Generation that declares the device and is launched without a volume gets an empty scratch disk for that launch, so one rebuilt Generation serves both kinds of create.
In such a launch Docker keeps its data on the sandbox's own disk.
A Generation that declares the device, has Docker in its image and was built before the guest agent did this refuses to start Docker without a volume, and must be rebuilt.
The volume's size is the class the Generation declares, 10 GiB unless `SOMA_PREPARE_VOLUME_GIB` names 20 or 40, and a volume of another size is refused.

## Releasing Generations a host no longer needs

Do not delete entries from the prepared store by hand: `soma-api` holds every entry open.
Ask it for a plan instead, naming every reference the control plane may still launch:

```sh
curl -s -X POST -H 'x-soma-tenant: soma-platform' http://127.0.0.1:18787/v1/prepared/prune \
  -d '{"keep": ["soma-default:G20-sr1", "node:22@1024"]}'
```

The answer lists what is kept, what would be removed, and what is refused, each with a reason and its unshared bytes.
Nothing changes until the same request is sent with `"apply": true`.
Each family keeps its newest certified entry older than its pin as a rollback target; add `"keep_previous": false` to drop it in the families your `keep` list pins.
[ADR 0054](../../engineering/adr/0054-release-prepared-generations.md) states the keep rule and what refuses a removal.

## Terminal sandbox records

`soma-api` keeps a destroyed or failed sandbox's durable record for ten minutes, so an exact repeated request still gets its first answer, and then releases it.
A sweep runs every minute; after a restart, records the earlier process left are released ten minutes after the first sweep.
The runner's `/healthz` reports `state_records`, the records the state store held after the last sweep; a number that keeps growing is a store that is filling.
[ADR 0055](../../engineering/adr/0055-release-terminal-machine-records.md) states the rule.

## What this gives you, and what it does not

**What works today.** Hardware-isolated sandboxes restored from a certified snapshot and driven through the command line, MCP, or HTTP surfaces on a compatible KVM host, including a bounded prepared-machine HTTP path.

**What a production sandbox service still needs, and is not built yet:**

- Many concurrent sandboxes with capacity admission, so one host can serve a fleet safely.
- A jail around the virtual machine process.
  Today the VM runs inside the command line process rather than as a separately confined `soma-vmm` process.
  This is the most important gap before anything faces untrusted users.

The full path from this development setup to a production admitted service is tracked in [the public KVM Backend audit](../../engineering/reviews/2026-08-30-public-kvm-backend-audit.md), the [MIOSA custom sandbox rollout plan](../../engineering/operations/miosa-custom-sandbox-rollout.md), and the ticket map in [the VMM decision map](../../engineering/research/vmm-decision-map.md).

## Teardown

Stop any running sandbox with the command line, remove the prepared store and head directories under `/srv/soma`, and if a tunnel was opened to reach the host, close it.
Rotate any credential that was shared to gain access.
