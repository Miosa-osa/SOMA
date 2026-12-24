# 0088 - Runner project placement and project identifiers

Status: Proposed

Amends [ADR 0080](0080-runner-project-scope-and-lifetime-ledger.md).

## Context

ADR 0080 confined a project-scoped key to the sandboxes of its projects, with one stated gap: a sandbox with no project answered to every key of its tenant.
A scoped key's create that named no project made such a sandbox, and so did an unscoped key's.
The control plane feeds a workspace-pinned key as a key scoped to that one workspace, so a pinned key could command and destroy any sandbox that had been created without a `project_id`, whichever workspace it belonged to on the platform.
The routes that reach durable state for a sandbox the runner holds no record of trusted the tenant label alone, for every key.

The runner also accepted any non-empty string as a create's `project_id` and wrote it to the journal.
The control plane stores a project as a UUID, so one such line could not be stored, and the journal of that runner stopped being ingested for every tenant.

A journal acknowledgement of `200` that stored none of a batch made the shipper post the same batch again at once, with no pause.

## Decision

### Where a create is recorded

`Projects::place` in `crates/soma-api/src/runner/principal.rs` is the rule.

- An unscoped key's create is recorded in the project it names, or in none.
- A scoped key's create is recorded in the project it names, which must be one of the key's, or `403 {"error":"forbidden"}` as before.
- A scoped key's create that names no project is placed in the key's scope entry when the key has exactly one.
  The entry is kept as the sandbox's `scope_id`, in the runner's record and in the lifetime ledger, and decides who reaches the sandbox.
  It is not a `project_id`: the journal lines of that sandbox carry a null `project_id`, as they did before this decision.
- A scoped key with several projects that names no project receives `400 INVALID_PARAM` with `details.field` `project_id`, because naming one would succeed.
- A key scoped to no project at all receives `403 {"error":"forbidden"}` whether or not it names a project, because nothing it could name is inside its scope.

### Why the placed entry is not journaled

A scope entry is not always a project.
The control plane feeds a workspace-pinned key as a key whose `projects` list holds its workspace identifier, and that is the only kind of scoped key it feeds today.
A pinned key that names its real project is outside that list and is refused, so the placed entry is the only value such a key's sandbox could ever carry.
Written to the journal's `project_id`, it would attribute the usage and audit rows of every such sandbox to a project that does not exist.
`Placement` in `crates/soma-api/src/runner/principal.rs` therefore keeps the two apart: `project_id` is what the caller named and is all the journal carries, and `scope_id` is the entry the create was placed in.
`Owner::scope` reads the named project first and the placed entry second, and that is what `Caller::owns` and a retained checkpoint's `answers_to` compare with a key's scope.
A fork and a restore take both values from their source.
A ledger entry written without `scope_id` reads as having none.

### Who a sandbox with no project answers to

`Caller::owns` in `crates/soma-api/src/runner/owner.rs` and `Projects::reaches` replace the second rule of ADR 0080.

- A sandbox with a placed scope entry answers to the scoped keys whose scope holds that entry, and to every unscoped key of its tenant.
- A sandbox with no project and no placed entry answers to every unscoped key of its tenant.
- It answers to a scoped key only when that key created it.
- A sandbox the runner holds no record of answers to a scoped key on fork and restore only through an indexed checkpoint of that sandbox that is inside the key's scope, and never on the removal of a checkpoint the index does not hold.
  An unscoped key is still vouched for by the tenant label.
- A restore on that path is recorded in the checkpoint's project.

The exception for the creating key exists for sandboxes made before this decision, whose scoped creator would otherwise lose them at the upgrade.

### The checkpoint index is kept by tenant

A checkpoint id is the caller's own `operation_id`, so two tenants can choose the same one, and one tenant can give it to checkpoints of two of its sandboxes.
The index is the source the rules above read a checkpoint's scope from, and as first built it was keyed by that id alone.
A second tenant's capture under the same id replaced the first tenant's entry: the first tenant's `DELETE /api/v1/checkpoints/{id}` was then answered `404`, and its scoped keys lost fork and restore from that checkpoint.
No tenant read another's checkpoint through it.
`CheckpointIndex` in `crates/soma-api/src/runner/service/checkpoint/index.rs` now keeps its entries by tenant and id, with one entry for each sandbox the tenant captured under that id.
A lookup names the caller's tenant and, where the route names one, the sandbox, so another tenant's entry is not found and the delete goes on to the path that reads the request body.
An id one tenant used on two sandboxes names neither by itself: the by-name delete is answered `404` until the sandbox-scoped route or a body names the sandbox.

### What a project identifier is

A create's `project_id` must be a hyphenated UUID of 36 characters, in either case.
It is recorded and journaled in lower case.
Anything else receives `400 INVALID_PARAM` with `details.field` `project_id`.
An empty string is still read as no project.

### A journal acknowledgement that stores nothing

`stalled` in `crates/soma-api/src/runner/shipper.rs` is the rule.
An acknowledgement below the first offset of the batch it answers is treated as a failed delivery: the shipper logs the acknowledgement, the batch's first offset, the epoch and the journal's runner name, and backs off from 250 milliseconds to 10 seconds before it posts again.
An answer that is not `200` is logged with up to 200 printable characters of its body, so a refusal that names the runner it expected reaches the operator.

## Upgrade and rollback

- A lifetime ledger entry gains `scope_id`, and an entry without it reads as having none, so this build reads every entry an earlier build wrote.
- A runner built from `main` has no ledger, and the rule for a rollback to it is in ADR 0080: the ledger is cleared before this build starts again.
  The sandboxes then recovered have no project and no placed entry, so each answers only to the unscoped keys of its tenant until it ends.
- A runner built with the ledger of ADR 0080 and without this decision exists only as an intermediate build of the same round, and it is the hazard this section records.
  It reads an entry that carries `scope_id` and ignores the member, because the entry does not refuse unknown members.
  It writes a sandbox's entry again when it settles the sandbox's record, and the entry it writes has no `scope_id`.
  After a rollback to such a build and a later upgrade, a sandbox whose entry was rewritten has lost its placed entry: it answers to the unscoped keys of its tenant and to the scoped key that created it, and to no other key of the scope it was placed in.
- Nothing restores a dropped `scope_id`; the journal never carried it.
- The checkpoint index is memory in both builds, so its change of key needs no migration.

## Consequences

- A scoped key no longer reaches a sandbox with no project unless it created it, and receives `404`.
- The journal is unchanged for a create that names no project: its `project_id` is null, whatever the key's scope.
  Usage for such a sandbox is attributed to the tenant and the key, and to no project.
- A pinned key that names its workspace identifier as `project_id` is inside its scope, and that value is journaled as the project it named.
  This was so before this decision, and only the control plane can end it, by feeding project identifiers or by refusing workspace identifiers in that field.
- A key scoped to no project that named none received `400` in the first form of this decision and receives `403` now.
- A caller that sent a `project_id` that is not a UUID now receives `400` where its sandbox was created before.
- A sandbox recovered with no ledger entry has no project and no creating key, so it answers only to unscoped keys of its tenant until it ends.
- A key that was re-scoped to another project keeps reaching the sandboxes it created with no project before this decision.
- The control plane is told nothing new on the wire by the shipper; a control plane that answers `409` for lines naming the wrong runner is handled by the existing backoff.
- A tenant that gave one checkpoint id to checkpoints of two sandboxes must name the sandbox to delete either.
- Sandbox visibility on the platform, where a private sandbox answers only to its creator and the organization's administrators, is not known to the runner and is not enforced by it.

## Evidence

The author of the change reported these runs, on a Linux container with no `/dev/kvm` and against a fake facade.

- `a_scoped_key_reaches_no_projectless_sandbox_and_creates_inside_its_scope` passed, and fails on the earlier rule because the exec is served.
  It also asserts that the placed create's journal line and a later exec line carry a null `project_id`, that another key of the same entry reaches the sandbox, and that a key of another entry receives `404`.
- The create parameter tests that refuse `"project_id":"my-app"` passed.
- `a_key_scoped_to_nothing_is_forbidden_to_create_rather_than_asked_for_a_project` and `a_key_with_several_projects_is_asked_to_name_one` passed.
- `an_acknowledgement_that_stores_nothing_is_backed_off_and_then_resent` in `crates/soma-api/tests/runner/stall.rs` passed against a fake control plane on mTLS that answers `200 {"acked":0}`: at most 6 posts left in 1.5 seconds, and the first line arrived once the control plane stored lines.
  With the stall check removed from `ship_batch` the same test fails on the post count.
- `tenants_that_name_a_checkpoint_alike_each_keep_their_own` and `a_name_one_tenant_used_twice_needs_its_sandbox` in `crates/soma-api/src/runner/service/checkpoint/tenants_tests.rs` drive the index through the runner's handler.

Nothing was run on KVM, no restart of a runner holding real machines was exercised, and the shipper was not run against a real control plane that drops lines.
The control plane's side of the workspace-pinned feed was read and not run.
The rollback rule above was read from the code and not exercised.
