# 0079 - Platform-only host routes and admission refusals

Status: Proposed

## Context

Three loopback routes read or change what every tenant on a host shares, and answered any identified caller.
`GET /v1/capacity` reports the whole host's load and names sandboxes no tenant owns.
`POST /v1/prepared/prune` releases prepared Generations for every tenant, and `PUT /v1/prewarm` replaces every tenant's warm pool.
Their siblings `GET /v1/prepared` and `POST /v1/prepared/generations` already answered the platform tenant only.

Commands, filesystem calls and terminal calls wait for one turn at their sandbox while they hold a pooled facade.
Enough of them at one busy sandbox held every facade, so one tenant could make the host refuse every other one.
Nothing bounded the connections the service held, or the total time a slow client took to send a request.

Autosize answered `404 machine_not_found` for a running sandbox it could not reach, and accepted a range for a machine that can never be resized.

## Decision

The three host-wide routes answer the `soma-platform` tenant only, and any other identified caller receives `403 platform_only`.
`GET /v1/prewarm` stays open to every identified caller.

The service refuses work it cannot admit instead of letting it hold the pool:

- One sandbox may have an eighth of the workers in flight on commands, files and terminals, or four when that is more, and always leaves one worker to the others unless the pool has only one.
  The next request receives `429 sandbox_busy`.
- One tenant may have three quarters of the workers in flight on those routes, beyond which it receives `503 runtime_busy`.
  The platform acts for every tenant, so only the per-sandbox bound applies to it.
- A stop or a destroy is never counted, so it always reaches a busy sandbox.
- A restore and a resume from a suspension start a machine, so they count toward the concurrent create limit.
- A connection beyond the connection limit receives `503 connection_limit`.
- A request whose head or body takes longer than 60 seconds in all to arrive receives `408 request_timeout`.

All of these refusals are retryable.

Autosize answers `503 resize_unavailable`, which is retryable, for a sandbox it could not reach, and `501 unsupported_backend` to a range for a machine whose size cannot change while it runs.

## Compatibility

The new error codes are additions, so the API minor becomes 1.15.
The three `403` gates and the autosize status change from `404` to `503` are narrowing under the compatibility rule in `docs/product/reference/api-surface.md`, which asks for a new major.
This decision makes a one-time exception and keeps major 1.
Serving the old behavior beside the new one would keep the hole open, and the listener is reached only through a trusted caller that chooses the tenant it states.

## Deployment order

This decision breaks every caller that does not send the platform tenant on `PUT /v1/prewarm`, `POST /v1/prepared/prune` or `GET /v1/capacity`: each receives `403 platform_only`.
The MIOSA control plane must send the platform identity, the tenant `soma-platform`, on all three before any host runs this build.

A control plane that calls any of the three routes must state the `soma-platform` tenant before a host runs 1.15.
A caller that sets the prewarm targets under a tenant name of its own is refused by 1.15, and the host then keeps whatever targets it already had.
Hosts at 1.14 and earlier accept `soma-platform` on all three routes, so the caller can change first with no loss.

1. Deploy the caller that states `soma-platform` for `PUT /v1/prewarm`, `POST /v1/prepared/prune` and `GET /v1/capacity`.
2. Confirm on a 1.14 host that its prewarm targets are still set.
3. Deploy 1.15 to the hosts.

Do not deploy 1.15 to a host whose control plane has not completed the first step.
Rolling a host back to 1.14 needs no change in the caller.

## Consequences

A tenant can no longer read the host's load, empty its warm pool, or release its prepared Generations.
A client that sends more concurrent requests to one sandbox than its share must handle `429 sandbox_busy` by retrying; before, it waited for the turn or received `503` when the pool was full.
A two-worker service lets one sandbox have one such request in flight, so a service meant for concurrent use of one sandbox needs at least five workers to reach the floor of four.

## Evidence

The author of the change reported that `crates/soma-api/tests/admission.rs` and the version tests of `soma-api` passed, and that its other integration tests passed when run one by one.
The full suite was not run, no control plane was tested against this build, and nothing was run on KVM.
