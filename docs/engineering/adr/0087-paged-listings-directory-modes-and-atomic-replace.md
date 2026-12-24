# 0087 - Paged listings, directory modes and atomic replacement on the filesystem routes

Status: Proposed

Amends: [ADR 0051](0051-guest-api-level-and-ranged-files.md)

## Context

The loopback filesystem routes are how a control plane reads and writes files in a sandbox.
Three of them answered success while doing less than the caller asked.

- `filesystem/list` sent one listing request from the start of the directory.
  The guest carries at most 1024 entries in one answer, and fewer when names are long, and says that more remain.
  The route reported `more_entries: true` and refused an `offset`, so a directory larger than one answer could not be read to its end.
- `filesystem/mkdir` took a path only.
  It always made missing parents, and the directory got the guest's default mode, so a caller that needed a private directory or a failure on a missing parent got neither.
- `filesystem/write` writes its records straight into the target and fixes the length on the last one.
  A transfer of more than one record that stops part way leaves a new head on the old tail.

The guest protocol already carries what each needs: an entry offset on both listing requests, a `parents` flag on the directory request, and `Create`, `SetMode`, `Stat` and `Rename`.

## Decision

The facade gains three operations, and the routes gain optional fields that select them.

1. `FileOperation::ReadDirectoryFrom { path, offset }` lists a directory after skipping its first `offset` entries.
   `filesystem/list` accepts `offset`, and a listing that says more remain names the offset that continues it in `next_offset`.
2. `FileOperation::MakeDirectoryWith { path, parents, mode }` makes a directory with a stated mode, or without making its parents.
   `filesystem/mkdir` accepts `parents`, which defaults to true, and `mode`, within `0o777`.
   The mode is set on a directory the call created and never on one already there, and parents made on the way keep the guest's default, as `mkdir -p -m` has it.
   The host asks what is at the path first, and anything already there, a symbolic link to a directory included, is handed to the plain request with no mode set and nothing removed.
   For an absent path the host makes the parents and then the last name alone, without `parents`, so that success proves this call made the directory.
   A last name that another process took in between is likewise handed to the plain request.
   A directory whose mode could not be set is removed again, so a repeat does not find it and report success.
   With `parents` and a mode, `/x/.` means `/x`, and an absent path whose last name is `..` is refused as `wrong_kind`.
   As first built, making the parents of either made the directory itself at the default mode, and the call reported success without the mode.
3. `FileOperation::Replace { path, bytes }` replaces a file in one step.
   `filesystem/write` accepts `atomic`, which defaults to false.
   The host reads the target's kind and mode, creates a hidden sibling named `.soma-write-<random>` exclusively at that mode, fills it, and renames it over the target.
   A target that is neither a regular file nor absent is refused as `wrong_kind`.
   A failed transfer removes its sibling and leaves the target as it was.
   That includes a sibling whose creation failed after the guest opened it, and excludes only a creation refused because the name was taken.

Each is a new operation and not a new field on an old one.
ADR 0051 records why: a worker built before the operation fails to decode it and the call fails, where a field it did not know would be ignored and the call would answer the wrong thing.
A request that states none of the new fields is carried as the operation every worker already serves.

The three operations are three more file requests in the `vmm-control` packet protocol between the jail supervisor and the worker, so `CONTROL_PROTOCOL_VERSION` in `crates/soma-vmm/src/control/mod.rs` is 4.
As first built they were added under version 3, and a review found the number unchanged over a changed packet set.
`soma-vmm --version` and the worker's identity line state 4, and a supervisor and a worker of which one states 3 refuse each other when the worker starts (ADR 0099).

A stated mode and a replacement need guest API level 2, and are answered `unsupported` by an older guest before any part of them is sent.
A listing offset needs no level, because both listing requests have always carried one.

The API version becomes 1.18.

## Consequences

- A caller reads a directory of any size by following `next_offset` until `more_entries` is false.
  The order is the guest kernel's and the offset counts entries, so a directory that changes between two listings can repeat an entry or miss one.
  A caller that needs a consistent view must not change the directory while it lists.
- A directory is created at the guest's default mode and then set to the stated one, so it is briefly wider than asked while it is still empty.
- A replacement is a new file.
  It keeps the old file's permission bits and takes `0o644` when there was none, it belongs to the guest agent's user whoever owned the old file, and another name of the old file keeps the old contents.
  A write that must keep the owner or the other names uses the plain write.
  This is why the replacement is asked for and is not the default.
- A session that ends in the middle of a replacement leaves the sibling behind and the target untouched.
  Nothing removes that sibling later.
- A replacement costs three more guest requests than a plain write, and a mode on a directory two more.
- A worker that is older than this change refuses the three operations with a backend failure, and a sandbox it holds serves them only after it is started again by a newer one.
  That is the case of a machine host that was started before the upgrade and keeps its worker; a worker started after it is paired by number, and an unpaired one is refused before it is asked anything.
- The runner's own `fs/` and `files/` routes are unchanged: they already stage and rename every write, and their listing still reads one answer.

## Not decided here

The guest reports a full filesystem as `failed`, the cause it uses for everything it does not name.
Naming it needs a new failure code in the guest protocol, and a guest may send a new code only to a host that has said it reads one.
That is recorded in `README-pending-decisions.md`.

## Evidence

Unit tests drive the host side of the replacement and the directory sequence against a scripted guest: the target is only ever inspected, the sibling is created at the old mode, a failed write or a failed creation removes it, and a mode is not applied to a directory already there, to a link to one, or to one another process made first.
Another drives a path that ends in `.` and one that ends in `..`.
Integration tests of the loopback routes show the fields reaching the engine as the new operations and a listing followed to its end by `next_offset`.
`a_worker_from_another_commit_release_or_protocol_is_refused` in `crates/soma-vmm/src/control/pairing.rs` asserts that a worker stating protocol 3 is refused.
Nothing was run against a real guest agent or on KVM.
