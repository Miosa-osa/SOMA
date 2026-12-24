# 0099 - A worker states its release before it is asked anything

Status: Proposed

## Context

The supervisor of a jailed machine and the `soma-vmm` worker it executes speak the `vmm-control` packet protocol.
No packet carried the protocol version.
The stated reason was that the two always come from one installed release, because the worker is executed from that release's binary for each launch.

Nothing held that to be true.
The worker is a separate file whose path the supervisor reads from `SOMA_VMM_BINARY`.
An installer can replace that file while an older `soma-api` keeps running, and a control plane was found to pin and swap the two files independently.
A supervisor would then drive a worker whose packets it reads under another layout.
The protocol number is also not a complete test: verbs have been added to the protocol without the number changing.

## Decision

The worker states what it is in the first packet it sends.
That packet was its jail attestation, and it is now the attestation followed by three lines.

```
vmm_control=<control protocol version>
vmm_release=<release version>
vmm_build=<full source commit, with -dirty when the tree differed, or unknown>
```

The supervisor reads the lines before it reads the attestation, and it asks nothing of a worker unless all of these hold.

- The lines are present, in that order, with nothing after them.
- `vmm_control` equals the supervisor's `CONTROL_PROTOCOL_VERSION`.
- `vmm_release` equals the supervisor's release version.
- `vmm_build` equals the build the supervising binary declared.

A library cannot read the commit its binary was built from, so `soma-api`, `soma` and `soma-mcp` declare it once at start with `soma_local::declare_build`.
A process that declares nothing compares the protocol and the release and not the commit.
Two builds that were not told their commit both state `unknown` and compare equal.

A worker that fails the check is refused with the backend failure `Unavailable`, which `soma-api` answers as `503 backend_unavailable` and not retryable.
The reason is written to the jailed worker log as `worker refused: not the worker this release installed (<reason>)`, where the reason is `unstated`, `malformed`, `control-protocol`, `release` or `build`.
An attestation that does not describe a jail is still refused as an isolation failure, as before.

This decision did not change `CONTROL_PROTOCOL_VERSION`, which was 3 when it was made.
No request or reply packet changed with it, and a pair from one release exchanges the same packets after the first.
The file requests added later on the same branch did change the packet set, and the number is 4 for them; `docs/product/reference/versioning.md` lists what each number carries.

## Consequences

- `soma-api` and `soma-vmm` must be installed as a pair from one build, and the old `soma-api` must be stopped before the worker file is replaced.
  A host where they differ refuses every jailed launch until the pair is repaired, where before it launched with packets that might not mean the same thing.
- An older supervisor refuses a newer worker as well, because it reads the attestation strictly and meets a field it does not know.
  It reports that as an isolation failure and not as an unpaired worker.
- A machine host started before an upgrade keeps the worker it already holds.
  The check is made when a worker starts, so an upgrade does not disturb a running machine.
- A developer who builds the two binaries from different commits, or one from a clean tree and one from a changed tree, is refused.
  Building both without `scripts/build-identity.sh` leaves both `unknown`, which is accepted.
- The packager builds the worker and the service in two Cargo invocations of one script run.
  A step between them that changes a tracked file would mark one of the two `-dirty` and the pair would refuse itself.
- A control plane that reports a host's release by a digest should take the digest of `soma-vmm` into account, or rely on this refusal.

## Evidence

The tests in `crates/soma-vmm/src/control/pairing.rs` cover the encoding, the strict reading and each mismatch.
`a_worker_from_another_release_is_refused_before_anything_is_asked_of_it` in `crates/soma-local/src/backend/kvm/jailed/primed/tests.rs` drives the supervisor's end over a socket pair and shows an unpaired worker is sent nothing but a shutdown.
None of these start a jail or a machine.
The worker's side is one more string in a packet it already sent, under the same system call filter, and it was not run on a host with KVM.
