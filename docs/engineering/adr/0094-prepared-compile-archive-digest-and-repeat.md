# 0094 - A prepared compile is held to its archive digest and a repeat is answered from the installed entry

Status: Proposed

## Context

`POST /v1/prepared/generations` compiles a prepared Generation from a rootfs archive or an OCI layout on the host, as ADR 0061 and the 1.14 surface describe.
Three defects showed when a control plane drove it.

A control plane that builds a rootfs knows the SHA-256 of the archive and nothing else, so it pinned its reference to that digest.
A pin names the OCI manifest a Generation is certified from, and for an archive that manifest is one SOMA generates around the archive.
Every such request was refused with `422 verification_failed`, and only after the import and the normalization had run.
The refusal did not say which digest would have been accepted, and no response carried it.
Nothing held the archive to the digest the caller had computed either.

A compile runs in the request and takes minutes for a large root filesystem.
The Generation identity binds the memory snapshot the compile captures, so compiling one source twice gives two identities.
A caller whose first request outlived its own timeout therefore repeated it, waited for a second compile, and received `409 reference_conflict`.
The reference documentation promised `200` for an identical repeat, which held only for a certified bundle.

An operator installs an entry by hand by copying it to `<store>/.incoming-<name>` and renaming it into place.
The store skipped only the directory named exactly `.incoming`, so a copy cut short was read as an entry with a reference and no identity.
The hosted backend preloads every entry when it opens and refuses to open on a damaged one, so one interrupted copy stopped the service from starting.

## Decision

### The request states the archive digest

`PublishPreparedRequest` gains `rootfs_tar_sha256`, optional, as `sha256:` and 64 lowercase hexadecimal digits.
It is accepted only with `rootfs_tar_path`.
The archive is hashed while its bytes are copied into the generated layout, so the digest compared is the digest of the bytes compiled.
A different archive is refused with `422 verification_failed` before anything is built.

A pin keeps its one meaning: it must equal the digest of the OCI manifest the Generation is certified from.
The store checks it again at every launch, so a pin over the archive bytes cannot be admitted without a second meaning for the same syntax.
For an archive the pin is now checked as soon as the layout is generated, and the refusal names the generated manifest digest.
A caller that knows only the archive digest publishes under a tag and states the digest in `rootfs_tar_sha256`.

`PreparedSummary` gains `oci_manifest_digest`, the digest a pinned reference to the entry would carry.
It is `null` for an entry that does not resolve, as every other field is.

### A repeat is answered from the installed entry

`PublishPreparedRequest` gains `reuse_existing`, a boolean that defaults to `false` and is accepted only with a compile source.

Before compiling, the service looks the reference up as a launch would.
It answers `200` with the installed summary, and compiles nothing, when all of these hold.

- The entry resolves.
- The caller asks for the installed entry: the reference is pinned to a digest, or the request names the `generation_id` the entry has, or the request sets `reuse_existing`.
- The entry has the requested vCPUs, boot memory, memory ceiling, disk, lifetime and compiler policy, with the defaults an absent field takes.
- The entry was certified from the source the request names.

The last condition is checked and not assumed.
The OCI manifest of a layout is read from the layout, and the manifest generated around a rootfs archive is a function of the archive bytes alone.
An entry records the digest of the manifest it was compiled from, as `source.oci_manifest_digest`.
The service therefore derives the manifest digest of the request's source and compares the two.
For an archive that is one pass over its bytes, and a second over a compressed one, with no layout written: seconds against the minutes of a compile.
`soma_generation::prepared::rootfs_tar_digests` reports the archive digest and the generated manifest digest from the same code that writes the layout.
Both it and the layout writer open the archive path once, without following a symbolic link at its last component, check on the open file that it is a regular file within the size bound, and hash both digests from that one handle.
As first built, the path was checked with `lstat` and then opened, twice for a compressed archive, so a path replaced between the steps could give the digests of two different files.
A symbolic link is refused by the open itself, with the same `VerificationFailed` text as before.
A path that exists and cannot be opened now answers `CompileFailed` "failed to open rootfs tar", and a FIFO at the path no longer holds the open.
On a platform that is not unix the link check and the open are still two steps.
An archive that is not the one `rootfs_tar_sha256` states is refused with `422 verification_failed` here as in a compile, so no path answers for an archive the caller did not hash.
A source that differs from the entry's, or that cannot be read, is not answered from the entry, and the request is compiled.

A compile that ends in a conflict is answered under the same conditions, which covers a repeat that arrived while the first compile was still running.
Any other request is compiled as before, and a different Generation for a claimed reference is still `409 reference_conflict`.

The guest kernel and the guest agent the entry was built with are not compared.
A host whose kernel or agent has changed since answers a repeat with the installed entry, which still carries the older ones, and `created` is `false`.
Comparing them would turn that answer into a second compile and a `409`, because the reference stays claimed by the installed entry.
A caller that wants a Generation with the current kernel and agent publishes it under a new reference.

`reuse_existing` is therefore a request for `200` in place of `409` when the content is the same, and not a statement the service relies on.
An earlier draft of this record took it as the caller vouching for the content, on the ground that the store could not compare.
That was wrong: the entry does record its source manifest, and a control plane that rebuilt a template under an unchanged tag would have been answered with the older Generation as if it were the new build.

### Wire compatibility

`PublishPreparedRequest` refuses unknown fields.
A service before 1.18 refuses a request that carries `rootfs_tar_sha256` or `reuse_existing` with `400 invalid_input`, as a body it cannot read.
A caller gates the two fields on `GET /v1/version`, or names `1.18` in `soma-api-version` and is answered `400 api_version_unsupported` by an older service.
Both fields have defaults and the summary only gains a field, so a caller written before 1.18 is served as before.

### Staging names are not entries

Every name under the prepared root that starts with `.incoming` is staging.
The lookup, the preload, the catalog, the publisher's search for an existing claimant and the prune survey all pass over it.

### One entry that cannot launch does not stop the service

The preload logs an entry that is uncertified, damaged, linked or ambiguous, and passes over it.
A request for its reference is refused with the same reason, and every other sandbox of the host is served.
As first built the preload failed on it, so one image that was prepared and never certified kept the whole service down after a restart.
An image named by `SOMA_PREWARM_REFERENCE` that is in such a state is logged too, and the machine hosts are prepared without a machine of it.
The service still refuses to start when the root is missing, unreadable or a link, and when an entry whose name is not derived from its reference has a reference that cannot be read, because that refuses every lookup.

## Consequences

- A control plane can publish a rootfs archive without knowing how SOMA wraps it, and a truncated or replaced archive is refused by its digest.
- A repeated compile is cheap and tells the caller the installed `generation_id`.
- A caller that reuses a tag for other content is never answered with the older Generation: the request is compiled and ends in `409 reference_conflict`.
- A repeat reads its source again, so the source must still be at its path, and a repeat of a large archive costs one hash of it.
- A compile still runs inside the request, so a caller needs a timeout longer than the compile, or it repeats the request.
- An interrupted hand copy no longer stops the service, and nothing removes it: a prune does not see it, so the operator who started the copy removes it.
- A directory whose name starts with `.incoming` can never be an entry, including one an operator named that way on purpose.
- The rootfs source is still a tar archive.
  A filesystem image such as ext4 is not accepted.

## Evidence

`a_rootfs_archive_is_held_to_its_stated_digest_and_a_pin_to_the_generated_manifest` in `crates/soma-generation/tests/prepared_compile_pins.rs` passed on a Linux x86_64 host with no `/dev/kvm`.
It covers the two refusals and shows both precede the build.
`rootfs_tar_digests` is held to the layout writer in the same test, for a plain and a compressed archive.
In `crates/soma-local/src/backend/kvm/prepared/publish/tests/repeat.rs`, `a_repeated_compile_is_answered_from_the_installed_entry_only_when_it_matches` and `a_compile_that_loses_the_commit_is_answered_by_the_winner_only_when_it_matches` passed on the same host, which has no `/dev/kvm`; neither test starts a machine.
`a_replaced_archive_path_never_mixes_the_digests_of_two_files` in `prepared_compile_pins.rs` renames two archives over the path while it is read 100 times, and asserts that a symbolic link is refused by the open.
The first shows a rebuilt archive under a reused tag is not answered from the entry and that a wrong stated digest is refused.
The second supplies the compile step, and shows a conflict becomes `200` only for a pinned, named or `reuse_existing` request whose shape and source match, and stays `409` otherwise.

No compile was run to completion: that needs a KVM host to capture the snapshot, and none was available.
Both tests install the entry from a certified bundle whose manifest records the generated manifest digest of the test archive, not from a compile.
The agreement between the shape comparison and what a compile writes into a manifest is therefore shown by reading the code and not by a run.
`a_compiled_entry_answers_the_repeat_of_its_own_request` in the same file compiles a fixed and a live-resize shape and repeats each request.
It is ignored without `/dev/kvm`, a configured host compiler and `SOMA_TEST_ROOTFS_TAR`, and it has not been run.
Until it has, the repeat is unverified against a compiled entry.
