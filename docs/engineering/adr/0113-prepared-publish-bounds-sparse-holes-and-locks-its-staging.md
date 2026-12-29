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

- The files a bundle has ingested may hold at most 352 GiB of holes together, and one file at most 160 GiB.
  That is what the largest certified bundle can hold: its writable disk twice, as the empty template and as the captured disk, and its memory image once.
  160 GiB is the largest writable disk a compiler policy admits, and 32 GiB the largest memory.
  As first written the bound was 64 GiB for a bundle, chosen and not measured, so a bundle of a 160 GiB disk was refused, and one of a 40 GiB disk was as soon as it held its captured disk.
  A bundle that declares more is refused with "bundle declares more sparse holes than allowed" before the file that crosses the bound is read.
- For an archive, the holes are what its sparse headers declare.
  For a directory, the holes of a file are its length minus its allocated blocks, so on a file system that compresses, compressed data counts as holes.
- An entry on a path the ingest does not take, which is anything under `snapshot/`, the store ledger and the staging names, is stepped over and never expanded, sparse or not.
  Only its stored bytes count toward the 256 GiB of bytes a bundle may store, and its holes count toward nothing.
- A sparse entry that follows a PAX extended header is refused with "bundle archive sparse entry carries extended headers".
  The tar reader takes the stored size of an entry from a PAX `size` record when there is one, so a record of zero in front of a sparse header made the header's size field a claim about bytes that were not in the archive.
  That claim widened the metadata allowance of the next entry and kept the entry's holes out of the hole bound.
  With no extended header the size field is the count the reader itself steps over, and the reader refuses an entry whose data blocks do not add up to it.
  As first written, this record gave the 64 GiB bound and the metadata allowance as holding for every archive; with such a record in front of a sparse entry neither did, and a review read a 48 MiB entry name whole into memory through the publish path to show it.
  After each ingested entry the ingest also checks that the bytes it read are the stored size the hole charge was computed from, and refuses the entry otherwise.
  That second check cannot be reached with the tar reader at the version this repository pins, and has no test of its own.
- Any other sparse entry within the bound is accepted as before, however many runs its map has.

### Sparse maps

`crates/soma-generation/src/generation/prepared/archive/sparse_map.rs` reads a sparse entry of an archive back.

The map of a GNU sparse entry lists its data in slots of 24 bytes, four in the entry's header and 21 in each extension block behind it.
The tar reader turns each slot into one or two pieces and, when the entry is read back through it, removes each finished piece from the front of a vector, so that costs time that grows with the square of its slot count.
The bound on the metadata of one entry is 8 MiB, which admits about 344,000 slots.
As first written, this record took the hole bound for the bound on the work a small archive can demand.
A review published an 8.3 MiB archive whose one entry mapped 342,304 slots of no bytes and held a core for 307 seconds before the entry was refused for its name.
The next form refused an entry the ingest takes that mapped more than 2,048 slots, and an archive whose entries mapped more than 32,768 together.
That form called the memory image under `snapshot/` exempt and overlooked that a certified bundle holds the same image again as a blob the ingest takes.
The store leaves a hole for every 64 KiB read that is all zero, so the blob of a 512 MiB image can have up to 4,096 runs, and a review had one of 2,500 refused.

- The tar reader opens an entry and validates its map, and no sparse entry is read back through it.
  The ingest decodes the map again and reads the entry from the stream in one pass, in time linear in the slots and bytes of the entry.
- There is therefore no bound on the slots of an entry or of an archive beside the 8 MiB of metadata one entry may bring, and a slot of no bytes is accepted wherever the tar reader accepts it.
- The reader consumes the extension blocks itself and shows only the header's four slots, so the ingest keeps the header bytes of the entry being opened, at most 8 MiB, and decodes the map from those.
  It decodes them with the tar crate's own types and refuses the entry with "bundle archive sparse map could not be accounted for" unless the blocks it walked are exactly the bytes the reader took behind the header.
- The tar reader still means to step over the stored bytes the ingest took past it, so the stream answers it that many bytes without reading, and the next header is found where it is.

The bytes a bundle may store are bounded at 256 GiB, holes not counted.
As first written that total counted holes too, so a 160 GiB disk and its capture alone passed it.

### Staging directories

`crates/soma-generation/src/generation/prepared/incoming.rs` holds the rule.

- Every staging directory directly under `.incoming` is held by an exclusive advisory lock on the directory itself for as long as its owner lives.
- A directory is created, and an abandoned one is claimed, under a lock on `.incoming`, so a directory is never seen between its creation and its lock.
- A directory whose lock can be taken belongs to nobody and is removed, at most 64 for each publish, outside the `.incoming` lock.
- Process identifiers are not used as evidence, because they repeat and two containers that share a store can both be process 1.

## Consequences

- A bundle whose ingested files hold more holes than these bounds is refused, as an archive and as a directory.
- A bundle of a 160 GiB disk is accepted only while its disks are sparse: written out in full, as a tar archive made without sparse entries does, two of them pass the bytes a bundle may store.
- A bundle staged on a compressing file system can be refused for holes it does not have.
- The holes an archive's sparse headers declare can make the host hash at most 352 GiB of zeros that the archive does not carry, where it was 64 GiB.
  Only the operator of a host can publish ([ADR 0115](0115-platform-only-host-routes-and-admission-refusals.md)), and an honest bundle of the largest disk costs the same.
  A compressed archive can make it hash more: zeros it carries as data compress to almost nothing and count as bytes and not as holes, so only the 256 GiB a bundle may store bounds them.
  A review had a 2 MB `.tgz` hash 2 GiB that way, and as first written this record gave 64 GiB as the bound for every archive.
  Beside that hashing, reading an entry back costs time linear in the bytes and the map the archive holds for it.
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
- `an_entry_with_more_holes_than_any_disk_is_refused` and `a_sparse_entry_on_a_skipped_path_is_stepped_over_without_being_expanded` cover an archive.
- `a_directory_bundle_is_held_to_the_hole_bound_an_archive_is` covers a directory with a sparse file larger than any disk; it was not run against the code before the fix, because that would hash the file.
- `a_captured_bundle_of_every_disk_size_a_policy_admits_fits` and `a_bundle_is_held_to_its_holes_and_to_its_stored_bytes_together` charge the budget and hash nothing; no bundle of a 40 or 160 GiB disk was published.
- `claimed_stages_are_removed_without_holding_the_incoming_lock` covers the reclaim.
- `a_fragmented_memory_image_is_accepted_with_its_store_blob` publishes nothing and extracts an archive that holds an image of 40,000 runs under `snapshot/`, two blobs of as many runs and entries behind them, and compares every staged byte.
  It fails on the form of this record that bounded the slots.
- `a_map_of_slots_without_bytes_costs_no_more_than_its_length` uses the shape of the first review's archive with 340,000 slots, once well named and once not.
  Neither test asserts a time.
- `a_read_back_entry_cut_short_is_refused` covers an archive that ends inside an entry.
- The fuzz target `bundle_archive` publishes its input through `publish_prepared_bundle`, as given and laid out as a sparse entry of up to 340,000 slots.
  It was built after the entries were read back in one pass and was not run since.
  Before that, built without a sanitizer and without coverage instrumentation, it ran into the 10 second limit of `scripts/fuzz-smoke.sh` on an 85-byte input that lays out the review's shape, with the bounds on slots switched off.

No test runs publishers of two builds on one store, and no real bundle was measured for its holes.
The author of the first form of this record did not rerun the tests; the tests of sparse maps were run on a Linux x86_64 host when the entries came to be read back in one pass.
Nothing was run on KVM.
