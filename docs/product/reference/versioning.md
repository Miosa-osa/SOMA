# SOMA versioning and releases

## The three versions

SOMA has three kinds of version, and each has one owner in the code.

| Version | Owner | Definition |
| --- | --- | --- |
| Release | `VERSION`, `[workspace.package]` in `Cargo.toml`, read in code as `soma_version::RELEASE` | The Semantic Versioning number of one tagged source tree, shared by every crate and every binary built from it. |
| API | `soma_api::API_VERSION` | The `MAJOR.MINOR` of the HTTP surface `soma-api` serves under `/v1`, which every response names and a client may require. |
| Protocol | one constant per protocol, in the crate that owns its encoding | The version of one wire protocol between two SOMA processes, which every binary that speaks it lists. |

The release version says which source a binary came from, the API version says what a client of the service may rely on, and the protocol versions say which processes can talk to each other.
They move independently: a release can leave the API and every protocol unchanged, and a protocol can change without changing the API.
[The API surface](api-surface.md) records every API version and its compatibility rule.

## Version line

SOMA follows Semantic Versioning 2.0.0.
The first stable release will be `1.0.0`.
Development builds leading to that release use `1.0.0-alpha.N` and `1.0.0-rc.N` versions so an unfinished sandbox cannot be confused with the stable release.
The current source version is recorded in both `VERSION` and the Cargo workspace package metadata.

Before `1.0.0`:

- `1.0.0-alpha.N` names a tagged development release while any admission gate below is still open, and each new tag increments `N`.
- `1.0.0-rc.N` names a release candidate once every gate has evidence at one revision, and only fixes land between candidates.
- `1.0.0` is a candidate that needed no further fix.

After `1.0.0`:

- A backward-compatible defect or security fix increments the patch version, such as `1.0.1`.
- A backward-compatible capability increments the minor version, such as `1.1.0`.
- An incompatible change to a stable public contract increments the major version, such as `2.0.0`.

## Stable public surface

The stable compatibility promise covers the portable library use cases, documented host operations, request and receipt semantics, fault behavior, command-line interface, and supported configuration.
Generation manifests, guest-agent messages, snapshots, and local wire frames carry their own explicit format or protocol versions because stored artifacts can outlive one process release.
A release must reject incompatible artifacts and messages rather than guessing, silently upgrading, or falling back to a weaker execution path.

An internal Rust module, private trait, unpublished test adapter, or diagnostic field is not a stable public contract unless the release documentation says otherwise.
Changing an implementation detail does not require a major release when externally observable semantics and supported artifacts remain compatible.

## Protocol versions

Every wire protocol between two SOMA processes has one named constant in the crate that owns its encoding, and every binary lists the ones it speaks in `--version`.
A frame or message a build does not understand is refused, never guessed at.

| Name | Between | Owner | Where the number travels | Skew rule |
| --- | --- | --- | --- | --- |
| `guest-application` | the host runtime and the guest agent | `soma_guest::APPLICATION_PROTOCOL_VERSION` | the header of every frame | Exact. The agent is built into each Generation, so a new number needs Generations rebuilt with the new agent, and a host that must keep running older Generations has to accept both numbers before any Generation carries the new one. |
| `guest-api` | the host runtime and the guest agent | `soma_guest::GUEST_API_LEVEL` | the agent's answer to the level probe of ADR 0051 | Either side may be newer: a host sends a request of a level only to a guest that answered at least that level. Level 2 is stat, rename and ranged files; level 3 is an argument of up to 32 KiB in one `Execute` record (4 KiB before); level 4 is Suspend (ADR 0034). |
| `launch-page` | the host runtime and the guest agent | `soma_guest::LAUNCH_PAGE_SCHEMA_VERSION` | the launch page itself | Exact: the page layout is part of what a Generation is certified with. |
| `hostd` | the local runtime and `soma-hostd` | `soma_hostd::protocol::PROTOCOL_VERSION` | not carried | Lockstep: a host runs the daemon and its clients from one release, and an unknown frame is answered with the `Protocol` failure code. |
| `netd` | the local runtime or `soma-hostd`, and `soma-netd` | `soma_netd::PROTOCOL_VERSION` | not carried | Lockstep, as for `hostd`. |
| `vmm-control` | the jail supervisor and the `soma-vmm` worker | `soma_vmm::control::CONTROL_PROTOCOL_VERSION` | stated once by the worker, after its attestation, with its release and commit | Lockstep, and enforced: the supervisor asks nothing of a worker that states another protocol version, release or commit ([ADR 0099](../../engineering/adr/0099-worker-states-its-release-before-it-is-asked-anything.md)). |
| `runner` | the public runner in `soma-api` and the control plane | `soma_api::runner::control_plane::RUNNER_PROTOCOL_VERSION` | the `soma-runner-protocol` header of every feed and journal request | The control plane may be newer and must keep serving every version still installed on a host; a runner skips and logs a feed event it does not know, so new event kinds are additive. The control plane states its own version in the same header of its feed response, and one that states none is sent no journal line that version 3 added, except for a sandbox that already has such a line. A control plane that has stated 3 must therefore keep accepting those lines on every node, also after it stops stating it. |

### Guest API levels

Hostd protocol 3 adds fixed workspace restore stage, publish, and abort requests.
Hostd protocol 5 adds verified import into a detached workspace for a cold recovery.
Hostd protocol 4 adds reconciliation of an exact unfinished workspace restore after worker teardown.
Hostd protocol 6 adds the reversal of an unanswered workspace restore whose checkpoint has been discarded, named by its instance and operation, and the notice that a restore was answered, after which the disk it replaced may be removed ([ADR 0063](../../engineering/adr/0063-portable-resident-recovery.md)).
Hostd protocol 7 adds portable extra data-volume stage, commit, abort, detach, destroy, inspect, and per-instance listing frames (`VolumeKind::Data`, Sidecar v2, slots `0..=3`) along with failure codes `VolumeWrongTenant`, `VolumeAlreadyAttached`, `VolumeWrongKind`, and `VolumeInvalidSlot`.
The broker and host daemon must both support those requests for same-instance recovery of a mounted workspace.
Worker control protocol 3 carries the certified volume capacity on the same-instance recovery request.
Worker control protocol 4 adds three file requests: a directory listing from a cursor, a directory made with a mode, and a whole-file replacement whose bytes travel raw after the request header.
Worker control protocol 5 adds the request that captures a Generation in the jail ([ADR 0120](../../engineering/adr/0120-paused-sandboxes-outlive-a-reboot-and-capture-runs-in-the-jail.md)).
Worker control protocol 5 gives a checkpoint request the time its guest may take to write its files, and its answer what the guest did.
A supervisor and a worker that state different numbers refuse each other, so the pair is installed together as before.
Runner protocol 2 reads the optional `scopes` of a `key_upsert` feed event and enforces them on every runner route, and confines a project-scoped key to its projects.
A control plane that reads runner protocol 1 is serving a runner on which every key it feeds can use every route.
Runner protocol 3 adds the journal kinds `pause`, `resume` and `resize` ([ADR 0119](../../engineering/adr/0119-runner-refuses-what-it-ignores-and-reports-what-a-tenant-keeps.md)).
A runner writes them only while the control plane states version 3 or later in its feed response, so a control plane states it once every one of its nodes accepts those kinds.

The guest API level is the one protocol number a host learns at run time, from the agent's answer to the probe of ADR 0051, because a guest agent is built into each Generation and can be older or newer than its host.
Each level is defined once, here, and `soma_guest::GUEST_API_LEVEL` is the highest level this release speaks.

| Level | What a host may send | Defined by |
| --- | --- | --- |
| 1 | The original protocol: commands, terminals, and whole-file reads, writes, listings without metadata, existence checks, removals, and directory creation. A guest that does not echo the probe nonce is level 1. | The protocol before ADR 0051 |
| 2 | Everything in level 1, plus stat, rename, ranged reads and writes, permission changes, and listings with size, mode, and modification time. | ADR 0051 |
| 7 | Everything in the levels below, plus holding and releasing the workload around a capture, with an optional limit for writing its files first. | [ADR 0121](../../engineering/adr/0121-hold-the-workload-around-a-checkpoint-and-write-its-files-on-request.md) |
| 8 | Everything in the levels below, plus dynamic host-driven mount and unmount of up to four extra data-volume slots (`/dev/vdd..vdg` at `/mnt/volumes/0..3`) with read-only enforcement and `EBUSY` reporting. | Native multi-volume persistent storage |

A new level adds one row with what it allows, raises `soma_guest::GUEST_API_LEVEL`, and keeps every lower level working: a host sends a request of a level only to a guest that answered at least that level, and refuses it before the wire otherwise.

The exchange between a client and its resident machine host has no number on purpose.
A resident machine host outlives an upgrade of the binary that started it, so a newer client talking to an older host is the normal case.
The exchange therefore grows only by new tagged variants, which an older host refuses, and an existing variant never changes shape.
A change that cannot follow that rule needs an architecture decision and a versioned exchange.

Stored artifacts such as Generation manifests, snapshots, the machine state store, and execution receipts carry their own format versions beside their encoders, and a release that does not know a version rejects the artifact.

## `1.0.0` admission gates

The `v1.0.0` tag is forbidden until one exact revision earns all of this evidence:

- Locked formatting, linting, unit, integration, documentation, architecture, dependency, workflow, and secret checks pass.
- Ubuntu 24.04 x86_64 on a dedicated bare-metal host opens `/dev/kvm` and passes the required KVM capability checks.
- A digest-pinned OCI image is reproducibly converted into a certified Generation through the documented production pipeline.
- The public product path takes that OCI-derived Generation through a hardware-isolated KVM sandbox, authenticates the expected guest, repairs clone identity, reaches Ready, executes one bounded command, and stops with complete ownership-ledger cleanup.
- The public one-shot and managed-Machine library paths return versioned execution receipts that identify exact workload, backend, isolation, preparation, effective shape, timing boundary, outcome, and cleanup state without exposing secrets.
- Portable crates compile and pass their behavioral contract on supported Linux, macOS, and Windows client targets.
- Deterministic contract adapters, cross-builds, an empty-VM KVM probe, or a hand-built guest fixture cannot substitute for the OCI-to-isolated-sandbox product path.
- Failure injection proves that incompatibility, authentication failure, timeout, guest exit, and partial resource acquisition fail closed.
- The documented internal create and first-command latency targets pass on the certified host with retained raw samples.
- The exact 100-way ComputeSDK Burst TTI benchmark passes with median below 50 ms, p99 below 90 ms, 100 successful commands, and 100 successful cleanups.
- Release artifacts are built from the tag, carry SHA-256 checksums, and can be tied back to the source commit.
- The release notes state the exact supported host, architecture, artifact format, limitations, and retained validation evidence.

The first stable release requires the complete correctness, isolation, cleanup, and performance evidence together.
Passing macOS tests or a Linux cross-build cannot replace the real KVM gates.

## Release identity

Stable releases use annotated tags in the form `vMAJOR.MINOR.PATCH`.
Pre-releases use tags such as `v1.0.0-alpha.1` and `v1.0.0-rc.1`.
The tag version, `VERSION`, Cargo workspace version, crate versions, and generated artifact names must agree exactly.
A mismatch fails the release before an artifact is published.

The release workflow never changes the source version itself.
A reviewed source commit establishes the version first, and the immutable tag selects that exact commit for validation and packaging.
GitHub-generated release notes provide the change history so agents do not manually edit a generated changelog.

A release publishes these files, all built from the tagged commit:

| File | What it is |
| --- | --- |
| `soma-vX.Y.Z-source.tar.gz` | The committed tree, from `git archive`, byte-identical for one commit. |
| `soma-host-vX.Y.Z-x86_64-unknown-linux-gnu.tar.gz` | `soma-api`, `soma-hostd`, `soma-netd`, the static `soma-vmm`, the static `soma-guest-agent`, `prepare_from_template`, `capture_snapshot`, and `install_generation`. |
| `soma-vX.Y.Z-TARGET.tar.gz` | The `soma` command line and `soma-mcp` for Linux x86_64, macOS arm64, and Windows x86_64. |
| `soma-vX.Y.Z-manifest.json` | The release manifest described below. |
| `SHA256SUMS` | The SHA-256 of every other file. |

Each bundle also holds `BUILD-INFO.txt` with the tag, target, commit, and toolchain, the license files, and its own `SHA256SUMS`.
The workspace crates are not published to a registry: the public crates depend on crates that are not published, and the source archive is what ties a release to its source.

## Cutting a release

A release is cut from `main` in four steps.

1. Move the version in a pull request: `scripts/set-version.sh 1.0.0-alpha.2` rewrites `VERSION`, the workspace version, every requirement between workspace crates, and `Cargo.lock`, then runs the version contract.
2. Prove the release before tagging. On Ubuntu 24.04 x86_64, `SOMA_RELEASE_TAG=v1.0.0-alpha.2 scripts/check.sh release` runs the Linux validation, builds the source part, the host bundle, and the Linux client bundle, assembles them with the manifest, and verifies the result as a deployer would. The `Release bundle` workflow run by hand on the branch does the same for every target and publishes nothing.
3. Tag the merged commit with an annotated tag and push the tag:

   ```sh
   git switch main && git pull --ff-only
   git tag -a v1.0.0-alpha.2 -m "SOMA v1.0.0-alpha.2"
   git push origin v1.0.0-alpha.2
   ```

4. The tag runs the `Release bundle` workflow, which checks that the tag names the commit it built, builds every target, assembles and verifies the release, and creates a draft GitHub release with generated notes, marked as a pre-release when the version has a pre-release part. Publish the draft after reading it: `gh release edit v1.0.0-alpha.2 --draft=false`.

Anyone can verify a downloaded release with the same verifier the workflow uses, from a checkout of the tag:

```sh
scripts/verify-release-artifacts.sh release DOWNLOAD_DIR v1.0.0-alpha.2
```

The verifier refuses a release whose host archive has no `soma-vmm` record in the manifest, or whose `soma-vmm` is not statically linked, and it needs the `file` command when the release holds a host bundle.
Its `bundle` mode refuses a host bundle that does not name `soma-vmm` with "the host bundle holds no soma-vmm".
Before, a host bundle without the worker passed with no static check at all.

## Release manifest

`soma-vX.Y.Z-manifest.json` is the one machine-readable record of a release, schema `soma.release-manifest.v1`.
It is written by `scripts/assemble-release.sh` from the binaries' own `--version` reports, so it cannot claim a commit or a protocol a binary does not report.

```json
{
  "schema": "soma.release-manifest.v1",
  "release": "1.0.0-alpha.2",
  "tag": "v1.0.0-alpha.2",
  "prerelease": true,
  "commit": "2ec3789c4f1a8e9d0b1c2d3e4f5a6b7c8d9e0f1a",
  "commit_date": "2026-11-20T18:04:11Z",
  "rust": "1.98.0",
  "api_version": "1.0",
  "artifacts": [
    { "file": "soma-host-v1.0.0-alpha.2-x86_64-unknown-linux-gnu.tar.gz", "sha256": "...", "size": 12345678 }
  ],
  "binaries": [
    {
      "name": "soma-api",
      "archive": "soma-host-v1.0.0-alpha.2-x86_64-unknown-linux-gnu.tar.gz",
      "path": "soma-host-v1.0.0-alpha.2-x86_64-unknown-linux-gnu/soma-api",
      "sha256": "...",
      "size": 14658384,
      "release": "1.0.0-alpha.2",
      "commit": "2ec3789c4f1a8e9d0b1c2d3e4f5a6b7c8d9e0f1a",
      "reports_commit": true,
      "source": "clean",
      "profile": "release",
      "target": "x86_64-unknown-linux-gnu",
      "api_version": "1.0",
      "protocols": { "guest-application": 1, "guest-api": 2, "launch-page": 3, "hostd": 1, "netd": 1, "runner": 1 }
    }
  ]
}
```

`artifacts` lists every published file except the manifest and `SHA256SUMS`, and `binaries` lists every binary inside every bundle.
`reports_commit` is `false` only for the guest agent, which records no commit; its `commit` is still the release commit it was built from.

A deployer pins from the manifest instead of a bare checksum:

1. Choose the binary by `name` and `target`, and keep its `sha256`, `size`, `release`, `commit`, `api_version`, and `protocols` beside the pin.
2. Download `SHA256SUMS`, the manifest, and the named `archive`, and check the archive against both.
3. Extract `path` from the archive and refuse it unless its SHA-256 and byte size equal the pinned ones.
4. After installing, read `soma-api --version` or `GET /v1/version` on the host and refuse the host unless it reports the pinned `release` and `commit`.

To rebuild a released binary and compare it with its record, check out the commit and run the packager itself, for example `SOMA_RELEASE_TAG=v1.0.0-alpha.2 scripts/package-host-release.sh`, then compare the new `.binaries.json` with the manifest.
The packager is the reference build on purpose: Cargo unifies the features of every package in one invocation, so which packages are built together is part of the input, and the packager remaps the checkout and the Cargo home out of every path a binary embeds.
The guest agent is built by `scripts/build-guest-agent.sh` with the same two remappings, so it is reproducible across machines too, and so is the identity of a Generation that embeds it.

## Reading the version of a running host

The binary on disk answers `--version`, and a running `soma-api` answers `GET /v1/version` with the same facts plus the API version.

```sh
soma-api --version
curl -s -H 'x-soma-tenant: operator' http://127.0.0.1:8787/v1/version
```

Every response of the service also names its API version in `soma-api-version`, so a client learns it from any call.

`GET /v1/version` also carries `executable_digest`, the SHA-256 of the executable image the answering process runs.
The file at the installed path can be replaced while an older process keeps serving, so compare this field, and not a digest of the file, with the `sha256` of the pinned binary.
`soma-api` and `soma-vmm` are installed as a pair from one build: a `soma-api` refuses every jailed launch whose worker states another release or commit, so stop the service before replacing either file.

## Build identity

Every shipped binary answers `--version`, given as its only argument, with the same report.

```text
soma-api 1.0.0-alpha.2 (2ec3789c4f1a 2026-11-20)
release: 1.0.0-alpha.2
commit: 2ec3789c4f1a8e9d0b1c2d3e4f5a6b7c8d9e0f1a
commit-short: 2ec3789c4f1a
commit-date: 2026-11-20T18:04:11Z
source: clean
profile: release
target: x86_64-unknown-linux-gnu
api: 1.0
protocol.guest-application: 1
protocol.guest-api: 4
protocol.launch-page: 3
protocol.hostd: 1
protocol.netd: 1
protocol.runner: 1
```

The binaries are `soma`, `soma-mcp`, `soma-api`, `soma-hostd`, `soma-netd`, `soma-vmm`, `soma-guest-agent`, `prepare_from_template`, `capture_snapshot`, and `install_generation`.
The first line is for people and the `key: value` lines after it are a stable contract, which `soma_version::ParsedReport` reads back.
`api` appears only for `soma-api`, and each binary lists only the protocols it speaks.
A running `soma-api` reports the same facts at `GET /v1/version`.
`source` is `clean` when every file Git does not ignore matched the commit, `dirty` when one did not, and `unknown` when the build was not told.
A dirty build also marks its first line, as in `(2ec3789c4f1a-dirty 2026-11-20)`.
`soma version --format json` carries the same facts in the `soma.cli.v1` envelope.

The commit reaches a binary through `scripts/build-identity.sh`, which runs a build command with `SOMA_BUILD_COMMIT`, `SOMA_BUILD_COMMIT_DATE`, and `SOMA_BUILD_SOURCE` set from the local repository.

```sh
scripts/build-identity.sh cargo build --release --locked -p soma-api
```

The script reads no network and no clock: the date is the commit's own committer date, so one clean commit always produces the same report.
`soma_version::build!()` reads the three variables in the binary's own crate, and Cargo recompiles only those crates when they change.
A build script would have followed the commit too, but every crate that depends on it would then recompile on every commit, the host daemons and the local runtime included.
A binary built without the script reports its commit as `unknown`, which is true, rather than a commit it cannot prove.
The release workflow and `scripts/build-soma.sh` always build through the script.

The guest agent is the one exception and never records a commit.
It is built into every Generation and a Generation is addressed by its content, so a commit inside the agent would give every new commit a new Generation identity even when the agent had not changed.
The release manifest ties the agent's digest to the commit of its release instead.

## Support and backports

Before `1.0.0`, pre-release interfaces can change without backward compatibility, but each change still requires tests and an architecture decision when it affects a documented seam.
After `1.0.0`, security fixes are prepared against every supported release line that is affected and can be corrected safely.
The security policy names supported lines explicitly rather than assuming that every historical tag receives fixes.

A patch release must not weaken isolation, compatibility checks, cleanup, authenticated readiness, or benchmark accounting.
If a safe correction requires an incompatible contract, SOMA publishes a new major version instead of disguising the break as a patch.
