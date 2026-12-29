# 0119 - The runner refuses what it ignores and reports what a tenant keeps

Status: Proposed

The owner chose the direction of every section of this record on 2026-12-29.

## A create that asks for something the runner does not apply

### Context

A runner create that named a `region`, a `workdir`, `tags`, `metadata` or a disk size was answered `201`, and nothing of it was done.
The caller found out later, for example when a command ran in another folder than the one asked for.

### Decision

- `region`, `workdir`, `tags` and `metadata` join the fields a create refuses by name with `400 RUNNER_UNSUPPORTED_REQUEST`.
  The refusal comes before anything is launched.
- A field that asks for nothing is still accepted: absent, `null`, `false`, an empty string, an empty list or an empty object.
  A client library that always sends its default therefore keeps working.
- `disk_mb` and `disk_size_mb` follow the rule `cpu_count` and `memory_mb` already had: the size the sandbox gets is accepted, any other size is refused.

### Consequences

A caller that sent one of these fields with a value and never noticed that it had no effect is now refused.
Accepted fields that say who creates the sandbox or where it is recorded, such as `external_id`, are not part of this decision and are still ignored.
