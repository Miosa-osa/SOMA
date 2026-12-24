# 0113 - Prepared publish bounds sparse holes and holds its staging by a lock

Status: Proposed

## Context

The prepared Generation publish path in `soma-generation` accepts a bundle as a directory or as a tar archive.
Two of its rules changed while defects were fixed and neither was recorded.

An archive may hold GNU sparse entries, whose logical size is far larger than the bytes they store.
The ingest expanded and hashed every hole, so a small archive could make the host hash up to the 256 GiB a bundle may hold.

A publish stages its work in a directory under `.incoming`.
A directory a publisher left when it died was never removed, and nothing told it from one a live publisher was still filling.

## Decision

### Sparse holes

`crates/soma-generation/src/generation/prepared/ingest.rs` holds the bound, for both sources.

- The files a bundle has ingested may hold at most 64 GiB of holes together.
  A bundle that declares more is refused with "bundle declares more sparse holes than allowed" before the file that crosses the bound is read.
- For an archive, the holes are what its sparse headers declare.
  For a directory, the holes of a file are its length minus its allocated blocks, so on a file system that compresses, compressed data counts as holes.
- An entry on a path the ingest does not take, which is anything under `snapshot/`, the store ledger and the staging names, is stepped over and never expanded, sparse or not.
  Only its stored bytes count toward the 256 GiB bound on a bundle, and its holes count toward nothing.
- A sparse entry within the bound is accepted as before.

The 64 GiB figure was chosen and not measured against real bundles.

### Staging directories

`crates/soma-generation/src/generation/prepared/incoming.rs` holds the rule.

- Every staging directory directly under `.incoming` is held by an exclusive advisory lock on the directory itself for as long as its owner lives.
- A directory is created, and an abandoned one is claimed, under a lock on `.incoming`, so a directory is never seen between its creation and its lock.
- A directory whose lock can be taken belongs to nobody and is removed, at most 64 for each publish, outside the `.incoming` lock.
- Process identifiers are not used as evidence, because they repeat and two containers that share a store can both be process 1.

## Consequences

- A bundle whose ingested files hold more than 64 GiB of holes is refused, as an archive and as a directory; a directory source used to publish up to the 256 GiB total.
- A bundle staged on a compressing file system can be refused for holes it does not have.
- The most a hostile archive can make the host hash without storing it is 64 GiB of zeros.
- The refusal text for an archive changed from "bundle archive declares more sparse holes than allowed" to the sentence above.
- A publisher that dies leaves a staging directory that the next publish removes.

## Upgrade and rollback

- A publisher built before this change takes no lock on its staging directory.
  To this build such a directory looks abandoned while its owner is still filling it, and the next publish of this build removes it.
- A publisher built before this change, as of commit `acfd321`, removes only its own staging directory, so it does not disturb a publisher of this build; after a rollback, abandoned directories again stay until this build runs.
- The operating rule: let every publish of an older build on a store end, and stop the process that ran it, before a process of this build publishes to that store.
- Installed entries are not affected: the format of a prepared entry is unchanged, and the lock exists only while a publish runs.

## Evidence

The authors of the changes reported these tests as passing.

- `holes_are_bounded_across_the_archive` and `a_sparse_entry_on_a_skipped_path_is_stepped_over_without_being_expanded` cover an archive.
- `a_directory_bundle_is_held_to_the_hole_bound_an_archive_is` covers a directory with a 65 GiB sparse file; it was not run against the code before the fix, because that would hash the file.
- `claimed_stages_are_removed_without_holding_the_incoming_lock` covers the reclaim.

No test runs publishers of two builds on one store, and no real bundle was measured for its holes.
The author of this record did not rerun the tests.
Nothing was run on KVM.
