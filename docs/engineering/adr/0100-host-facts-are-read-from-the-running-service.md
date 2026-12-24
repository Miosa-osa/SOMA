# 0100 - Host facts are read from the running service

Status: Proposed

## Context

A control plane that places work on a host needs three facts about it: which release is answering, which prepared Generations a launch would get, and whether the durable volume store would take a new volume.
For each of them the control plane was found to read the host's files itself and restate a rule of SOMA's, because the service did not state the fact.

- It took the release to be the digest of the file at the installed `soma-api` path.
  That file can be replaced while an older process keeps serving, so the digest and the process can disagree.
- It parsed the prepared store's directories and file sizes.
  `GET /v1/prepared` already lists what a launch would get, with a refusal for an entry that would not launch.
  That listing, and every launch, answered from the Generation the process had admitted, and did not notice an entry replaced on disk until the service restarted.
  A host could therefore report one Generation from its files and launch another.
- It read `soma-hostd`'s environment file, assumed the daemon's default volume root and encrypted mount name, and applied a free-space floor of its own.
  The daemon decides those when an attach creates a volume, and nothing reported its answer in advance.
  This is SOMA#272.

## Decision

### The version answer names the running executable

`GET /v1/version` carries `executable_digest`, the text `sha256:` and the lowercase hexadecimal SHA-256 of the executable image the answering process runs.
It is read through `/proc/self/exe`, which names the running image after its path was renamed over or removed.
It is read once per process.
It is `null` when the image cannot be read, and on a target that is not Linux, which has no name for the running image apart from its path.

### A prepared entry replaced on disk is read again

A lookup that finds an admitted Generation reads the entry's `generation.id` and compares it with the admitted one.
When the file is gone, is a link, or states another Generation, the admitted value is dropped and the root is read as on a first lookup.
The replacement is verified in full before it is served, and an entry that is gone answers `not_prepared`.
When the file is there and cannot be read, nothing shows that the entry changed.
The request is then refused as `damaged`, and the admitted value stays, so the next lookup that can read the file is served from it without a second verification.
A prune counts the holders of the cached value before it removes an entry, and dropping that value on a failed read would have hidden a machine that still holds the Generation.
For the same reason, when the root is read again and holds the Generation that was dropped, as after an entry was moved to another name inside the root, the dropped value is cached again under the entry's new path while anything still holds it.
A machine launched from the old Generation keeps the handles it holds.
`GET /v1/prepared`, the create path and the prewarm path all resolve through this lookup, so they agree.

### The capacity report states the volume store's readiness

`soma-hostd` answers a new request frame, `VolumeStoreRead`, with whether its volume root is on the host's encrypted data mount, the free bytes of the root, and the reserve it keeps.
The frame is one byte, discriminant 24, and its reply has the tag 16.
A daemon built before the frame answers the `Protocol` failure code, as it does for any frame it does not know.
The frame protocol version stays as it is, because no existing frame changed.

`GET /v1/capacity` carries `volume_store`.

| Field | Type | Meaning |
| --- | --- | --- |
| `encrypted` | boolean | The volume root is on the host's encrypted data mount. |
| `available_mib` | integer or null | MiB free on the volume root, or null when the daemon could not measure it. |
| `reserve_mib` | integer | MiB the root keeps free, rounded up. |
| `accepts_new_volumes` | boolean | An attach that creates a volume would pass the daemon's encryption and room checks. |

`volume_store` is `null` when `SOMA_HOSTD_SOCKET` is not set, when the daemon cannot be reached, when it does not answer within one second, and when it was built before the frame.
The second covers the connect and the reply together.
It is set by a new client entry, `HostClient::connect_within`, which limits the socket's blocking calls to the time left; `HostClient::connect` and every other call on the daemon wait as before.
A bounded connect that runs out of time is reported as no reply, not as `ClientError::Connect`, which stays the one failure that means nothing is listening.
`accepts_new_volumes` is computed by the same function the daemon's create path uses, so the two cannot disagree about the rule.
The daemon's rule has no per-class floor: a volume is sparse, and a create is refused only when the root is below its reserve.
The report therefore has no field that says which class fits.

## Consequences

- A control plane can compare `executable_digest` with the digest of the release it installed, and treat a mismatch or `null` as an unknown release.
- A lookup that hits the admitted Generation now costs one bounded read of a file of at most 72 bytes.
  It was measured on no host, and it is on the create path.
- Replacing an entry by removing it and copying a new one leaves a window where the entry is absent or incomplete.
  A request in that window is refused, where before it was served the old Generation.
  A publisher that renames a complete entry into place has no such window.
- An entry removed from the root by hand stops being served at the next lookup, where before it was served until the service restarted.
- A machine that was prepared ahead from the old Generation is not found by this change.
  Whether such a machine can still serve a create after its entry was replaced was not examined.
- `volume_store` is a reading taken when the report is made.
  An attach can still be refused for a cause the reading does not cover, such as a key that cannot be sealed, and for room that was taken in between.
- A control plane should treat a `null` `volume_store` as not known, and must not read it as ready.
- A capacity request holds one pooled facade while it reads the daemon, so a daemon that listens and does not answer adds up to one second to each report and holds that facade for it.
  Before the bound it held the facade for as long as the daemon stayed silent.
  Reading the daemon without holding a facade needs a change to how a route is given its facade, and was not made.
- A one second bound can turn a slow answer into `null`, for example a `statvfs` on a volume root under heavy I/O.
  The value was chosen, not measured.
- A request that meets an identity file it cannot read is refused although the admitted Generation is intact.
  That is the same answer a first lookup of that entry gives.

## Evidence

`the_version_route_names_the_digest_of_the_running_executable` in `crates/soma-api/src/version/tests.rs` compares the field with the digest of the test's own image.
`an_entry_replaced_on_disk_is_read_again_instead_of_served_from_the_admitted_copy` in `crates/soma-local/src/backend/kvm/prepared/publish/tests.rs` replaces a published entry with another certified Generation of the same reference and reads it back through the lookup and the catalog.
`an_entry_whose_identity_cannot_be_read_keeps_its_admitted_value_and_its_holders` and `an_entry_read_again_as_the_same_generation_keeps_its_holders_counted` in `crates/soma-local/src/backend/kvm/prepared/publish/tests/held.rs` hold a Generation across both cases and ask the cache whether it is still held.
`a_bounded_client_stops_waiting_for_a_daemon_that_never_answers` in `crates/soma-hostd/tests/client_deadline.rs` connects to a socket that listens and never accepts.
The frame is covered in `crates/soma-hostd/src/protocol/tests/volume.rs`, the store's answer against real attaches in `crates/soma-hostd/src/volume/store/tests/capacity.rs`, and the report in `crates/soma-api/src/volumes/tests.rs`.
No test reads a mount table of a host with an encrypted data mount, and `GET /v1/capacity` was not exercised against a running daemon.
