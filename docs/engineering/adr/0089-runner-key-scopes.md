# 0089 - Runner key scopes

Status: Proposed

## Context

An API key carries a scope list, and the control plane checks it on every route of its standard pipeline.
The runner authenticated a key by looking it up in what the key feed had sent, and then served every route.
The feed carried no scopes, and it carried every key that held `sandboxes:create`.
A key minted only to create sandboxes could therefore run commands, read and write files, open tunnels and destroy sandboxes of its tenant by sending the request to a runner instead of to the platform.

## Decision

### The feed states a key's scopes

`key_upsert` gains an optional field, `scopes`.

- A list of strings is the key's scope list, and an empty list grants nothing.
- An absent or null `scopes` is a control plane that does not state them.
- Any other value grants nothing, and an entry that is not a string is ignored.
  A scope list that cannot be read narrows the key, and the upsert still replaces the earlier record.

The runner announces protocol version 2 in the `soma-runner-protocol` header of every feed and journal request.
Version 2 is the first that reads and enforces `scopes`.

### Every route requires a scope

`crates/soma-api/src/runner/service/scope.rs` holds the table, and the rules are the ones the control plane applies to its own keys.
A scope is granted by `*`, by the exact scope, by the resource wildcard `sandboxes:*`, and `sandboxes:create` is also granted by `sandboxes:write`.

| Scope | Routes under `/api/v1/sandboxes` |
| --- | --- |
| `sandboxes:create` | `POST` (create). |
| `sandboxes:exec` | `POST {id}/exec`, `POST {id}/exec/stream`, `GET {id}/tunnel/{port}`, a create that carries a `run` block (in addition to `sandboxes:create`), every `fs` and `files` call that is not a read, `POST {id}/filesystem/{op}` and `POST {id}/terminal/{op}`. |
| `sandboxes:read` | `GET` (list), `GET {id}`, `GET {id}/network`, `GET {id}/resources`, and the `fs` and `files` reads: list, read, stat and download. |
| `sandboxes:write` | `DELETE {id}`, `PATCH {id}`, `PATCH {id}/resources`, `POST {id}/pause`, `resume`, `stop`, `checkpoints`, `restore`, `fork`, `network/egress`, `DELETE {id}/network/egress/{window}`, `DELETE {id}/checkpoints/{checkpoint}` and `DELETE /api/v1/checkpoints/{checkpoint}`. |

`GET /healthz` needs no key.

A key whose scopes do not grant the route's scope receives `403` with the platform error body: code `FORBIDDEN`, `retryable` false, and `details.required_scope` naming the scope.
The check runs after the key is authenticated and rate limited and before the request is forwarded to the runner that owns the sandbox, which checks again.

### A key with no stated scopes

The runner's configuration gains `require_key_scopes`, false by default.

- False: a key whose record states no scopes may use every route, as before this decision.
- True: such a key is refused on every route with the same `403`.

The default keeps a control plane that does not send `scopes` yet working.
It also means that a runner on its default serves an unstated key without a scope check.

A key is unstated only while the feed has never stated scopes for it.
Once the feed has, a later `key_upsert` that leaves `scopes` out keeps the last scopes stated, in a delta, after a revoke, and in a snapshot.
The runner cannot tell a control plane that was rolled back, or that dropped the field, from one older than the field, so an omission must not widen a key it has seen restricted.
The runner remembers stated scopes in memory only: a restart forgets them, and so does a completed snapshot that no longer lists the key.
Between snapshots the runner keeps the stated scopes of the last 1024 revoked keys and no more.
Without that bound a feed that stays connected while keys are minted and revoked would grow the runner's memory with every revoked key, where the key table itself shrinks with each revoke.
A key revoked longer ago than that, and then published again without `scopes`, is therefore unstated again: the protection against a silent widening covers live keys and recently revoked ones, not every key the runner ever saw.

## Upgrade and rollback

- The runner's configuration file refuses unknown fields (`RunnerConfig` in `crates/soma-api/src/runner/config.rs`).
  A runner built before this decision, which includes one built from `main`, does not know `require_key_scopes` and does not start on a configuration that names it, whatever its value.
  The operating rule: remove the field from the configuration before a runner is rolled back to such a build, and add it again only after the upgrade.
- A runner rolled back to such a build announces protocol version 1, ignores `scopes`, and serves every key on every route.
  The control plane must feed it only keys that may use every route, as it must for any runner that announces version 1.
- The scopes the feed stated are held in memory, so a restart of either build starts with none and reads them again from the feed.

## Consequences

- Until the control plane sends `scopes`, nothing changes for any key.
- Once it does, a key is held on the runner to what the platform lets it do, and the control plane may feed a key that holds only some of the sandbox scopes.
- An operator should set `require_key_scopes` to true once the control plane sends `scopes` for every key, so that a regression in the feed fails closed.
- A control plane that reads protocol version 1 from a runner is serving one that enforces no scopes and must keep feeding it only keys that may use every route.
- A caller that matched on the body of a `403` sees a new shape for this refusal; the existing `403 {"error":"forbidden"}` answers are unchanged.
- The scope of `filesystem/{op}` is `sandboxes:exec` for reads as well, because the runner forwards those calls without reading the operation.

## Open

- Whether the default of `require_key_scopes` should become true in a later release.
- Whether a refused call should be journaled, so the control plane can audit it.

## Evidence

The author of the change reported these runs, on a Linux container with no `/dev/kvm` and against a fake facade.

- `a_create_only_key_cannot_exec_read_or_destroy` and `scopes_grant_what_the_control_plane_says_they_grant` passed.
  The first fails without the check in the dispatcher, because the exec is served.
- `an_upsert_that_omits_scopes_does_not_widen_a_restricted_key` sends feed lines through the key table and then a command through the runner.
- `revoked_keys_keep_their_scopes_only_up_to_a_bound` in `crates/soma-api/src/runner/key_entries.rs` mints and revokes 1224 scoped keys on one feed and reads back which of them are still restricted.

Nothing was run on KVM, and no control plane that sends `scopes` was exercised.
The rollback rule above was read from the code and not exercised.
