# 0086 - A launch reports success only once its network is proven

Status: Proposed

## Context

A session that holds its machine in the `machine-host` process can ask the network broker on a separate thread, which `soma-local` does unless `SOMA_ASYNC_ACTIVATION` is `0`.
`Session::launch` and `Session::assign` returned as soon as that thread had started.
The broker's answer, the raised link and the machine's Ready arrived later, and the first operation that needed them waited.

The Instance was therefore published as ready before its network was active, and a refusal by the broker appeared only at the first command.
The security rules of this repository forbid that, and no decision record allowed it.

## Decision

A launch or an assignment returns success only after the broker has accepted, the link is raised and the machine has reported Ready.

`Session::raise_the_link` in `crates/soma-vmm/src/sandbox/assign.rs` still asks the broker on its own thread for a deferred activation, and then waits for the outcome through `Session::settle` before it returns.
A refusal, or no answer within the ten seconds of `ACTIVATION_PATIENCE`, ends the session with `SessionError::Network`, and the launch reports it.

A jailed worker is not affected: `soma-local` already activated its network synchronously, after the worker sealed.

## Consequences

- A create on the path that is not jailed now takes as long as the broker takes to answer.
  Latency figures measured on that path with deferral on exclude that time and are not comparable with this build.
- A network refusal is now a failed launch instead of a failed first command.
- `SOMA_ASYNC_ACTIVATION` no longer changes when a launch returns, only which thread asks the broker.
  A remaining item: the comment on `activation` in `crates/soma-local/src/backend/kvm/network.rs` still says a deferred activation runs in the background while everything that needs the network waits for it, and that setting the variable to `0` restores the synchronous exchange.
  Both read as if a launch could return before its network is proven, which is no longer so; the comment is to be corrected when that file is next changed.
- Returning early again needs a new decision, and a state other than ready to publish until the session has settled.

## Evidence

The author of the change reported that `a_launch_with_a_deferred_activation_reports_only_a_proven_network` passed.
It covers an accepted and a refused activation against a stand-in for the machine thread.
Nothing was run on KVM, and the change in create latency was not measured.
