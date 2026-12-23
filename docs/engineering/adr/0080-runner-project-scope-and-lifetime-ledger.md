# 0080 - Runner project scope and the lifetime ledger

Status: Proposed

## Context

A runner API key can be limited to some of its tenant's projects.
The runner checked that scope when a sandbox was created, and afterwards compared only the tenant.
A key scoped to one project could therefore list, command, read, fork, restore and destroy the sandboxes of another project of the same tenant.

The runner also kept every lifetime in memory only.
The durable state store keeps a sandbox and its tenant label, but not its creation time, its deadline, its creating key or its project.
A restarted runner therefore gave every sandbox a fresh default lifetime, which dropped the tenant's hard cap and brought back an idle timeout the caller had turned off.

A call that held a sandbox also kept the reaper away from it at its hard deadline, so a reader that stopped reading without closing its connection could hold a sandbox past every limit.

## Decision

### Who a sandbox answers to

`Caller::owns` in `crates/soma-api/src/runner/owner.rs` is the rule, and the registry in `crates/soma-api/src/runner/sandboxes.rs` applies it wherever it looks a sandbox up for a key.

- A sandbox answers only to its own tenant and, within the tenant, only to a key whose project scope covers the project the sandbox was created in.
- A sandbox with no project answers to every key of its tenant.
- A sandbox outside the key's scope is answered as one that does not exist.
- Fork, restore and checkpoint deletion can reach durable state without holding the sandbox, so they ask `Sandboxes::reach` in `crates/soma-api/src/runner/sandboxes/lifetime.rs` before they trust the tenant label.
- A fork is recorded in its source's project.
- The in-memory checkpoint index records the project of the sandbox a checkpoint was taken from, and an indexed checkpoint outside the key's scope is answered as absent.

One case is still authorized by the tenant label alone: a sandbox this runner holds no record of, whose checkpoint is not in the index.
The state store keeps no project, so there is nothing else to ask, and a restore on that path is recorded with no project.

### What survives a restart

`crates/soma-api/src/runner/ledger.rs` keeps one file per sandbox, `lifetimes/<sandbox-id>.json`, under the configured journal directory.

- An entry holds `tenant_id`, `key_id`, `project_id`, `created_unix_ms`, `idle_s`, `hard_deadline_unix_ms`, `tenant_deadline_unix_ms` and `cap_pending`.
- Deadlines are wall-clock times, because a monotonic instant means nothing to the next process.
- An entry is written to a temporary name and renamed, but not synced: a process restart keeps it, and a loss of power also loses the sandboxes it describes.
- An entry that is missing, longer than 4096 bytes, unparsable, or for another tenant counts as no entry.
- A sandbox recovered with no entry gets the runner's default idle timeout, no key and no project, and owes its tenant's lifetime cap from its first recovery.
  `cap_pending` keeps that debt across a second restart, until the tenant's policy has arrived.
- An entry is removed when its sandbox ends, and a recovery removes the entries of sandboxes the registry does not hold.

A runner that cannot create the directory still serves, reports the failure on standard error, and keeps no lifetimes.

### When a held sandbox ends

A call that holds a sandbox delays only its idle timeout.
A hard deadline or a suspended tenant ends the sandbox under the call.

## Consequences

- A scoped key that relied on reaching another project's sandboxes now receives `404`, including on fork and restore; deleting such a checkpoint receives `404 CHECKPOINT_NOT_FOUND`.
- Listings made with a scoped key leave those sandboxes out.
- Project scope is not an isolation boundary for a sandbox that has no project: a sandbox created without one, or recovered without an entry, answers to every key of its tenant.
- On the first restart into this build no sandbox has an entry, so every running sandbox is recovered with no project and answers to every key of its tenant until it ends.
- `cap_pending` defaults to false when an entry does not state it.
- An operator who clears the journal directory also clears the lifetimes and projects.
- A long command, download or terminal can now be cut off at the sandbox's hard deadline.

## Evidence

The author of the change reported these runs, on a Linux container with no `/dev/kvm` and against a fake facade.

- The targeted runner library tests passed, including `a_scoped_key_reaches_only_the_sandboxes_of_its_projects` and `a_scoped_key_cannot_fork_restore_or_uncheckpoint_another_projects_sandbox`.
  The second failed when the restore check was removed.
- The registry tests for recovery, the pending cap, pruning and the hard deadline passed.
- Seven integration tests of the runner passed, two of them over HTTP/3.

Nothing was run on KVM, and no restart of a runner holding real machines was exercised.
The full test suite was not run for this record.
