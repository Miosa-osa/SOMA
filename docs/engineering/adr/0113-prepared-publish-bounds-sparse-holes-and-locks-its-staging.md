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
- A sparse entry that follows a PAX extended header is refused with "bundle archive sparse entry carries extended headers".
  The tar reader takes the stored size of an entry from a PAX `size` record when there is one, so a record of zero in front of a sparse header made the header's size field a claim about bytes that were not in the archive.
  That claim widened the metadata allowance of the next entry and kept the entry's holes out of the 64 GiB bound.
  With no extended header the size field is the count the reader itself steps over, and the reader refuses an entry whose data blocks do not add up to it.
  As first written, this record gave the 64 GiB bound and the metadata allowance as holding for every archive; with such a record in front of a sparse entry neither did, and a review read a 48 MiB entry name whole into memory through the publish path to show it.
  After each ingested entry the ingest also checks that the bytes it read are the stored size the hole charge was computed from, and refuses the entry otherwise.
  That second check cannot be reached with the tar reader at the version this repository pins, and has no test of its own.
- Any other sparse entry within the bound, and within the bounds on its map below, is accepted as before.

### Sparse maps

`crates/soma-generation/src/generation/prepared/archive/sparse_map.rs` holds the bounds, for an archive.

The map of a GNU sparse entry lists its data in slots of 24 bytes, four in the entry's header and 21 in each extension block behind it.
The tar reader turns each slot into one or two pieces and, when the entry is read back, removes each finished piece from the front of a vector, so reading an entry back costs time that grows with the square of its slot count.
The bound on the metadata of one entry is 8 MiB, which admits about 344,000 slots.
As first written, this record took the hole bound for the bound on the work a small archive can demand.
A review published an 8.3 MiB archive whose one entry mapped 342,304 slots of no bytes and held a core for 307 seconds before the entry was refused for its name.

- A sparse entry that is read back may map at most 2,048 slots, and all such entries of one archive at most 32,768 together.
  An entry over either bound is refused with "bundle archive sparse entry maps more pieces than allowed" or "bundle archive sparse entries map more pieces than allowed", before any of it is read back.
- A slot of no bytes is accepted only as the last slot of a map, where GNU tar writes one for a file that ends in a hole.
  Any slot behind one is refused with "bundle archive sparse map continues behind a slot of no bytes".
  This holds for an entry that is stepped over as well.
- An entry that is stepped over is never read back, so its map costs only the bytes it takes and keeps the 8 MiB bound alone.
  A memory image under `snapshot/` can therefore be far more fragmented than a file the ingest takes.
- The reader consumes the extension blocks itself and shows only the header's four slots, so the ingest keeps the header bytes of the entry being opened, at most 8 MiB, and counts the slots from those.
  It decodes them with the tar crate's own types and refuses the entry with "bundle archive sparse map could not be accounted for" unless the blocks it walked are exactly the bytes the reader took behind the header.

Both figures were chosen and not measured against real bundles.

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
  That is a bound on hashing and not on every cost: reading a sparse entry back also costs time in the square of its slot count, which the bounds on sparse maps hold to 2,048 slots for an entry and 32,768 for an archive.
- An archive entry the ingest takes whose map has more than 2,048 slots is refused, where it was read back before; a staged file with more data runs than that must be archived without sparse encoding or with its runs merged.
- An archive whose sparse map has a slot of no bytes anywhere but last is refused.
- An archive whose sparse entry follows a PAX extended header is refused.
  The sparse entries this code reads are those of GNU tar's `gnu` and `oldgnu` formats, which carry no extended headers; that was read from the format's documentation, and no archive written by GNU tar was run through the refusal.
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

- `a_size_record_cannot_understate_what_an_entry_stores` covers a PAX `size` record of zero in front of a skipped sparse entry, an ingested sparse entry and an ordinary entry; it was run on a Linux x86_64 host and fails on its first case without the refusal.
  Its second case, a 65 GiB hollow entry behind such a record, was not run against the code before the refusal, because that would hash the entry.
- `holes_are_bounded_across_the_archive` and `a_sparse_entry_on_a_skipped_path_is_stepped_over_without_being_expanded` cover an archive.
- `a_directory_bundle_is_held_to_the_hole_bound_an_archive_is` covers a directory with a 65 GiB sparse file; it was not run against the code before the fix, because that would hash the file.
- `claimed_stages_are_removed_without_holding_the_incoming_lock` covers the reclaim.
- `a_map_of_slots_without_bytes_is_refused_before_the_entry_is_read_back`, `a_read_back_entry_may_map_only_so_many_pieces`, `read_back_entries_share_one_bound_on_their_maps` and `a_stepped_over_entry_may_map_more_pieces_than_one_that_is_read_back` cover the bounds on sparse maps, each with a map that continues into extension blocks.
  The first uses the shape of the review's archive with 40,000 slots; the review's 342,304 were not rerun against the code before the bounds.
  With sixteen entries at the entry bound, the third ran in about one second in an unoptimized build on one Linux x86_64 host, which is the only measurement of the cost the bounds leave.
- The fuzz target `bundle_archive` publishes its input through `publish_prepared_bundle`, as given and laid out as a sparse entry of up to 340,000 slots.
  Built without a sanitizer and without coverage instrumentation, it refused an 85-byte input that lays out the review's shape in 28 milliseconds, and with the three refusals switched off the same input ran into the 10 second limit of `scripts/fuzz-smoke.sh`.
  It was not run under `cargo fuzz`, which was not installed where this was written, beyond 16,182 uninstrumented runs in 21 seconds that found nothing.

No test runs publishers of two builds on one store, and no real bundle was measured for its holes.
The author of the first form of this record did not rerun the tests; the tests of the bounds on sparse maps were run on a Linux x86_64 host when those bounds were written.
Nothing was run on KVM.
