# 0107 - The jail drops supplementary groups, and a worker serves without a request bound

Status: Proposed

## Context

A jailed child inherited the launcher's supplementary groups across the clone.
The launcher denied `setgroups` in the child's user namespace before it wrote the group map, which is what the kernel asks of a launcher without `CAP_SETGID`, and a denied `setgroups` also keeps the inherited list.
A launcher that runs as root therefore handed its groups to every machine process it jailed.

The `soma-vmm` worker ended after a fixed number of control packets, the number of terminal receipts its Machine retains, and exited with status 5.
A long-lived sandbox that was polled or driven through a terminal reached that number and lost its worker.

Both changes were in the code with no decision behind them, and the first changes a posture of the jail.

## Decision

### Supplementary groups

`crates/soma-jail/src/namespaces.rs` and `crates/soma-jail/src/process.rs` hold the rule.

- A launcher may set groups when it holds `CAP_SETGID` and `/proc/self/setgroups` reads `allow`.
  A state that cannot be read counts as a denial.
- Such a launcher leaves `setgroups` allowed in the child's user namespace, and the child empties its supplementary group list before it changes identity.
  The launcher then requires that the child holds no supplementary group before it accepts the child as jailed.
- Any other launcher writes `deny` first, as before, and its child keeps the inherited list.
- The startup system call filter denies `setgroups`, so the child cannot call it again once the filter is installed.

The posture change is this: in a child of a capable launcher `setgroups` is allowed by the user namespace and denied only by the filter.
Before, the namespace itself denied it for every child.

### The worker's request bound

`crates/soma-vmm/src/bin/soma-vmm/session.rs` no longer counts packets.
A session is bounded by the size of one packet and by what the Machine admits, and ends on a completed lifecycle, on a shutdown request, or when the control socket reaches end of stream.
Exit status 5 is no longer produced, and the number is kept unused so that an old record of it is never read as something else.

## Consequences

- A machine process jailed by a root launcher no longer holds the launcher's supplementary groups.
- The isolation of `setgroups` in such a child now rests on the filter, in a namespace whose own rule would let the call through.
  A change that widens the startup filter must keep `setgroups` denied.
- A launcher that is root inside a user namespace whose `setgroups` is already denied keeps the deny path, and its children keep the inherited groups.
- A supervisor that treated exit status 5 as an ordinary end of a worker no longer sees it.
- Nothing ends a worker for the number of requests it has served; a supervisor that does not follow the contract is bounded by the packet size and by the Machine's own state machine only.

## Upgrade and rollback

- A worker binary built before this change still ends after its packet bound, whatever supervisor drives it.
  A host is upgraded for this rule only when the `soma-vmm` binary it launches is replaced, and a worker already running keeps its old bound until its sandbox ends.
- A supervisor built before this change that meets a worker of this build never sees status 5, which it may only have logged.
- The group rule has no shared state: each launch applies the rule of the launcher that made it.

## Evidence

The authors of the changes reported these tests as passing.

- `the_drop_path_needs_the_capability_and_an_allowing_namespace` covers the four cases of the decision as a pure function.
- `a_session_outlives_the_receipt_window_and_ends_only_when_told` drives the worker's serve loop over a socket pair past the old bound, without a jail.

No test launches a jailed child and reads its groups; that is in the privileged live tests of `scripts/jail-live-tests.sh`, which were not run.
The author of this record did not rerun the tests.
Nothing was run on KVM.
