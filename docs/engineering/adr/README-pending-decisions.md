# Decisions waiting for an owner

This list holds decisions that a round of defect fixes raised and deliberately did not make.
Each needs an owner to choose, and then an ADR before the code changes.
Remove an entry when its ADR is written.

The ADRs from the same round, 0079 to 0086, and the amendment to ADR 0031 are proposed and also wait for approval.

## Defects left open because the fix needs a decision

### Tell a running command from an abandoned one

An inspection answers Ready for a record left executing by a process that died, for as long as its machine is up.
The next command, stop or destroy recovers the record.
Telling the two apart needs `StateStore` to offer a turn that can be tried without waiting, which is a public interface change.
The limitation is stated in `crates/soma/src/engine/managed_inspection/executing.rs`.

### Narrow the system call filter before the guest runs

A jailed worker narrows its filter only when the broker sends `Seal`, which is after the machine has reported Ready, so the guest first runs under the wide startup filter.
Decide whether the worker should seal itself before the first `KVM_RUN` and keep `Seal` as an acknowledgement.
It was not attempted because only a KVM host can show that the narrow filter admits every call from restore to Ready, and a missed call would end every jailed launch.

### Compile Generations with a network, a volume or a warm plan over HTTP

The compile path of the prepared Generation API builds isolated Generations only: its shape has no network, persistence, volume class or capture-time warm plan.
Decide the new request and summary fields, their defaults, how they select a compiler policy, and who may declare a warm plan, which runs commands at capture time.

### Say what a destroy did when a checkpoint is kept

Destroying a sandbox that has a published checkpoint stops it and keeps the checkpoint, but answers the state `destroyed`.
Decide between a distinct state and discarding the checkpoint on destroy.
Callers require `destroyed` today, so either choice is a wire change.

### Upload a prepared Generation from another machine

An inline bundle archive is limited by the general request body limit, which is sized for a 4 MiB file, so a bundle with a root filesystem and a memory snapshot does not fit.
Decide whether to add a platform-only streamed upload followed by a commit, as checkpoint import has, and document the limit of the inline field.

### Apply the path policy to forwarded filesystem routes

The runner forwards `filesystem/{op}` with any absolute path, while its `fs/` and `files/` routes refuse paths outside the platform's policy.
No isolation boundary is crossed, because a command can read the same paths.
Decide whether to apply the policy to the forwarded routes, which narrows what they accept, or to drop them.

### Take the peer table from the control-plane feed

The runner ignores the feed's `runners` event and uses the peers in its own configuration, so a new or moved peer needs a configuration change and a restart.
Consuming the event would let the control plane choose where client bearer tokens are forwarded, which is a change of trust, and the event carries no server name to verify.
Decide between peers from the feed and documented static peers.

### State the processor topology leaves from the machine

CPUID leaves `0xB` and `0x1F` keep the host's thread and core shifts on a machine with several processors, so the guest can group processors that are not siblings.
Correcting them changes the CPU template digest and would refuse every snapshot already captured.
Decide between a new contract version and accepting the older digest, as the bridge in ADR 0082 does.

## Follow-ups to decisions already proposed

- Whether to retire the legacy CPU template digest that [ADR 0082](0082-restore-installs-the-host-cpu-template.md) still admits.
- Whether to add an out-of-band count of dropped console bytes to `SerialCounters`, so a reader of the console in [ADR 0081](0081-bounded-serving-console.md) does not depend on a marker a guest can print.
- Whether reconciliation should report a missing publication table, which needs a new drift code in the protocol of [ADR 0083](0083-network-ledger-retention-and-port-records.md).

## Changed in the same round with no record yet

These are in the code, and an owner should decide whether each needs an ADR of its own.

- The runner charges request bodies it reads whole to a 256 MiB budget, at most 64 MiB for one tenant, and answers `429 runtime_busy` when either is full.
- The runner's QUIC listener makes a client prove its address with a retry before its connection counts against the connection limits.
- The `soma-vmm` worker no longer ends after a fixed number of requests, and exit status 5 is no longer produced.
- The jail empties the supplementary groups of its child when the launcher may set groups, which leaves `setgroups` allowed in that child's user namespace; the startup filter denies the call.
