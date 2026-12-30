# SOMA API surface

## Status

This page is the documented schema of the SOMA HTTP API that `soma-api` serves under `/v1`.
The `/v1/sandboxes` routes use the existing API vocabulary for creating and managing SOMA instances.
The `{instance}` path parameter is an Instance ID regardless of the software running in the guest.
A test in `crates/soma-api/src/version/tests/surface.rs` generates the surface from the router and the request bodies and fails when it differs from the block below, so the page and the code cannot drift apart.

## Access boundary

The host API at `/v1` accepts a tenant identity from `x-soma-tenant` and validates its format.
Keep it behind a trusted caller or gateway that verifies the client, authorizes the request, and supplies the tenant identity.
The platform runner at `/api/v1` has a separate bearer-key and tenant policy check. [Management-plane security](../../engineering/management-plane-security.md)

## The API version

The API version is `MAJOR.MINOR`, owned by `soma_api::API_VERSION`.
The major names the surface itself: it is the `v1` of every path and the `v1` of the `soma.api.v1` envelope.
The minor counts additive revisions of that surface.

Every response carries the version it was served under in the `soma-api-version` header, including refusals and the `101` of a tunnel.
A client may state the version it needs in the same request header, as `MAJOR` or `MAJOR.MINOR`.
The service refuses an identified request that needs a version it does not serve with `400 api_version_unsupported`, and a header it cannot read with `400 invalid_api_version`, before any route runs.
A request without the header is served as before, so a client written before the header existed keeps working.
An unidentified request is refused as unidentified first, so a caller with no tenant identity learns nothing about the surface.
`soma_api::ApiVersion::serves` is the check a client applies to the header it reads back: the same major, and at least the minor it needs.

`GET /v1/version` returns the API version, the build identity, and every protocol the service speaks, in the `soma.api.v1` envelope with the operation `service.version`.
It needs a tenant identity like every route and no sandbox facade.
From 1.18 the answer carries `executable_digest`, the text `sha256:` and the lowercase hexadecimal SHA-256 of the executable image the answering process runs.
It is the running image and not the file now at the installed path, so a caller that installed a release can tell whether that release is what answers.
It is `null` when the image cannot be read, and on a host that is not Linux ([ADR 0100](../../engineering/adr/0100-host-facts-are-read-from-the-running-service.md)).

```sh
curl -s -H 'x-soma-tenant: operator' http://127.0.0.1:8787/v1/version
```

## Compatibility rule

An addition increments the minor:

- A new route, or a new method on an existing path.
- A new optional request field.
- A new response field, a new error code, or a new value of an open string field.

Anything an older client cannot survive increments the major and is served beside the old major, never in place of it:

- Removing or renaming a route, a method, a request field, or a response field.
- Making an optional request field required, or narrowing what a field accepts.
- Changing the meaning, type, or unit of a field, or the status a refusal is carried under.
- Changing the envelope.

Request bodies refuse unknown fields, so a client cannot send a field a service at an older minor would silently ignore.
A client that needs a new field names the minor that added it in `soma-api-version`.

## What this version does not cover

The public runner surface under `/api/v1` is contract C2: byte-compatible with the platform API it replaces, and versioned by that API.
The runner names its own protocol to the control plane in the `soma-runner-protocol` header of every feed and journal request, as `docs/product/reference/versioning.md` describes.
Response fields and error codes are held to the rule above by each route's integration tests and by review, not by the generated surface.
`VolumeBody` accepts unknown fields because the control plane sends it, so its fields are not part of the generated surface.

## Runner keys, scopes and projects

These rules belong to the public runner under `/api/v1` and to its feed and journal with the control plane, so they are versioned by the runner protocol and not by `soma-api-version`.
A runner that enforces them names protocol 2 in the `soma-runner-protocol` header (ADRs 0088 and 0089).

A `create` line of the journal carries `cpu_count`, `memory_mb` and `disk_mb`, and a fork that makes a sandbox writes one with status 201 ([ADR 0112](../../engineering/adr/0112-runner-streams-journal-feed-and-intake-bounds.md)).
A pause, a resume, a restore and a resize that this runner carried out leave a `pause`, `resume`, `resume` and `resize` line, for a control plane that states runner protocol 3 or later ([ADR 0119](../../engineering/adr/0119-runner-refuses-what-it-ignores-and-reports-what-a-tenant-keeps.md)).
Each carries the `cpu_count`, `memory_mb` and `disk_mb` the sandbox has after it, and a `pause` line also `held_disk_bytes`, the disk space its own writes take.
What could not be read is left out, as the size is on the line of a repeated pause.
A size or a disk space that could not be read is left out.

The runner counts its key table as current up to the last heartbeat, or the beginning of the last completed snapshot, with no line lost since ([ADR 0112](../../engineering/adr/0112-runner-streams-journal-feed-and-intake-bounds.md)).
It answers every create, restore and fork `503 feed_stale` before the first snapshot has ended, once the table has not been current for `feed_stale_after_seconds`, and while a full snapshot it asked for over a lost line has not ended.
A line it cannot use, or whose `seq` is not above the last one, makes it ask for that snapshot, at most once a minute.
It does not wait for that minute over a line that may take access away and was not applied: a `key_revoke` that names no readable key, or, outside a snapshot, a `tenant_policy` or `key_upsert`, also when only its `seq` was wrong.
A `key_revoke` whose `key_hash` can be read is applied at once, whatever its `seq`.
A key the table does not hold is answered `503 feed_stale`, not `401`, until a first snapshot has ended.
`feed_age_ms` in `/healthz` is the time since the table was last current; it was the time since the last line of any kind.

A `key_upsert` feed event may carry `scopes`, a list of scope strings.
An absent or null `scopes` leaves the key unrestricted unless the runner's configuration sets `require_key_scopes` to `true`, in which case the key is refused on every route.
That holds only for a key the feed has never stated scopes for: once it has, an upsert that leaves `scopes` out keeps the last scopes stated, so an omission does not widen a key the runner still remembers.
The runner forgets a key's stated scopes when it restarts, and when a completed snapshot no longer lists the key.
Between snapshots it keeps the stated scopes of the last 1024 revoked keys only, so a key revoked longer ago than that and published again without `scopes` is treated as one the feed never stated scopes for.
A key whose scopes do not grant a route receives `403` with the platform error code `FORBIDDEN` and `details.required_scope`.
Create requires `sandboxes:create`, and also `sandboxes:exec` when it carries a `run` block.
Exec, exec stream, tunnel, every file call that is not a read, and the forwarded `filesystem` and `terminal` calls require `sandboxes:exec`.
List, get, `network`, reading `resources`, and the file calls list, read, stat and download require `sandboxes:read`.
Every other route requires `sandboxes:write`.
An open tunnel is held to its key as a new one is: about a second after the runner learns that the key was revoked, lost `sandboxes:exec` or the sandbox's project, or belongs to a tenant that may no longer use the runner, the tunnel is closed.
A key feed that is late or disconnected closes none.
Before, a tunnel stayed open for as long as its sandbox ran ([ADR 0035](../../engineering/adr/0035-tenancy-metering-and-observability.md)).

A `tenant_policy` feed event may carry `max_cpu_count` and `max_memory_mb`, the most one sandbox of the tenant may have.
A create, a new fork or a resize that asks for more receives `403` with the platform error code `PLAN_LIMIT_EXCEEDED` and `details` naming the `field` and its `limit`.
It may also carry `max_checkpoints` and `max_checkpoint_bytes`, the most checkpoints the tenant may have asked for on one host and the most disk space they may take there ([ADR 0119](../../engineering/adr/0119-runner-refuses-what-it-ignores-and-reports-what-a-tenant-keeps.md)).
Every `POST /api/v1/sandboxes/{id}/checkpoints` is one the tenant asked for; one past a limit receives the same `403 PLAN_LIMIT_EXCEEDED`, with `field` as `checkpoints` or `checkpoint_bytes`.
An absent or null field is no limit, so a control plane that sends neither gets the behavior from before they existed.
Sandboxes that already run and restores are not refused, so a tenant whose plan became smaller keeps its data in reach.

`GET /api/v1/checkpoints` answers the checkpoints of the key's tenant on this runner's host, and requires `sandboxes:read`.
Each entry carries `checkpoint_id`, `sandbox_id`, the receipt as `result`, `disk_bytes`, and `requested`, true when the tenant asked for it.
`disk_bytes` is counted as [What a tenant keeps on this host](#what-a-tenant-keeps-on-this-host) says, and the answer to a capture carries it as well, unless the host could not say.
It lists one host only, so a caller with sandboxes on several runners asks each.
A key limited to projects sees only the checkpoints whose project the runner knows, which after a restart excludes those of a sandbox that was destroyed before it.

A create's `project_id` must be a hyphenated UUID, and anything else receives `400 INVALID_PARAM`.
A key scoped to one entry that names no project has its sandbox placed in that entry, which confines the sandbox to the keys whose scope holds it.
The placed entry is not a project: the journal's `project_id` carries only a project the create named, and is null for a create that named none.
A key scoped to several projects must name one or receives `400 INVALID_PARAM`.
A key scoped to no project receives `403 {"error":"forbidden"}` on every create.
A sandbox with no project and no placed entry answers to the unscoped keys of its tenant and to the key that created it, and to no other scoped key.

A create that asks for something this runner does not apply is refused by name with `400 RUNNER_UNSUPPORTED_REQUEST`, before anything is launched ([ADR 0119](../../engineering/adr/0119-runner-refuses-what-it-ignores-and-reports-what-a-tenant-keeps.md)).
That now includes `region`, `workdir`, `tags`, `metadata`, and a `disk_mb` or `disk_size_mb` other than the size the sandbox gets.
Each of them was answered `201` before, with nothing of it done.
A field left at `null`, `false`, an empty string, an empty list or an empty object asks for nothing and is accepted.

The journal shipper treats a `200` acknowledgement below the first offset of the batch it answers as a failed delivery and backs off before it posts again.

## A runner call about another runner's sandbox

A sandbox id carries the tag of the runner that holds it, and every call about a sandbox belongs to that runner.
A runner asked about another runner's sandbox passes the call to its owner over the peer link and relays the owner's answer.
A relayed answer carries the header `soma-runner-url`, the owner's address as `https://<tag>.<public domain>`, so the caller can send its next call there directly.

A call the runner did not pass on is answered `421` with the body `{"error":"misdirected","runner_url":"<owner>"}`.
That is the answer when no peer is configured for the tag, when the link to the owner cannot be opened, when the request asks for a tunnel upgrade, and when its body is a streamed upload.
The owner has not seen such a request, so the caller sends the same request to `runner_url`.
`DELETE /api/v1/sandboxes/{id}/checkpoints/{checkpoint}` is answered this way like every other call that names a sandbox in its path, whatever its body, and never `404 CHECKPOINT_NOT_FOUND` by a runner that does not hold the sandbox.
A sandbox id in that path that cannot be read is answered `400 INVALID_ID`, where it was `404 CHECKPOINT_NOT_FOUND`.
`DELETE /api/v1/checkpoints/{checkpoint}` names no sandbox in its path: it is answered by the runner it was sent to, which answers `421` when the body names another runner's sandbox and `404 CHECKPOINT_NOT_FOUND` when the body names none and that runner has no record of the checkpoint.
What the body of either route states binds the delete.
A body that names its sandbox also reaches the checkpoints of one that was suspended, or whose last launch failed, for as long as the service keeps its record; those were answered `404 CHECKPOINT_NOT_FOUND` after a restart of the runner.
Only a checkpoint of the sandbox named in `sandbox_id` is removed, and when that sandbox holds none under the id the answer is `404 CHECKPOINT_NOT_FOUND`.
A checkpoint that does not carry the stated `state_digest` is kept, and the answer is `409 checkpoint_identity_mismatch`.
A body that cannot be read, or that names another sandbox than the path, is answered `400 INVALID_PARAM`.

A call that was handed to the owner's link and never answered is treated by its method.
`GET`, `HEAD`, `PUT`, `DELETE`, `OPTIONS` and `TRACE` are answered `421` as above, because sending one again does nothing the first did not.
Any other method, which is every `POST` and `PATCH`, is answered `502` with the platform error code `FORWARD_OUTCOME_UNKNOWN`.
That error is not retryable, and it carries the owner's address both in `details.runner_url` and in the `soma-runner-url` header.
It means the owner may have acted on the request: a command names no operation of its own, so one sent again after the owner started it would run twice.
A caller that receives it reads the sandbox's state from the owner at `soma-runner-url` and decides from that state whether to send the request again.

This is a known limit of the code: the runner cannot tell a request the owner received from one that never left.
A peer link that died while idle is found dead only when the next request is written to it, so a `POST` that never reached the owner is also answered `502 FORWARD_OUTCOME_UNKNOWN`.
The link is dropped on that failure, and the next call opens a new one.

A client that stops reading a forwarded answer, or leaves it, neither holds up nor cuts the other answers from that owner, because each forwarded call has a connection to the owner of its own.
A forwarded answer may wait for its client for 120 seconds in all over each 4 MiB the client takes.
Past that it is cut short: the stream is reset on HTTP/2 and HTTP/3, and the connection is closed on HTTP/1.1.
A command stream cut this way has no closing event, and its command runs on to its own end.
A runner sends one owner at most 512 calls at once, and a further one waits for one of them to end ([ADR 0112](../../engineering/adr/0112-runner-streams-journal-feed-and-intake-bounds.md)).

## Versions

| Version | Surface digest | What changed |
| --- | --- | --- |
| 1.0 | sha256:0228ba9996e88adacddbaf7b76a2409251b02e3090369f0ea2f4eb5da90d265f | The first explicit version: the surface as it stood when versioning began, plus `GET /v1/version`. |
| 1.1 | sha256:4d51f97ae8a2eb9d45febe33e9fabe26b3d7efb2e731da4306006c5bb23252e0 | Added resident sandbox pause and the paused inspection state. |
| 1.2 | sha256:4980e4a88be7043b08d0545246e4bd13f08bbfccc873b74a5ae3014002697099 | Added resident sandbox resume. |
| 1.3 | sha256:51e8e76a2b494f652d01c0432a93fd4cd6f63ed236f46c003a24784671ed418d | Added resident sandbox checkpoint capture. |
| 1.4 | sha256:72ef81e47b8bcd5f8a99584b709799b0e0482960580921a142b6d7f24f591e2e | Added same-sandbox restore from a published checkpoint. |
| 1.5 | sha256:c5481912fb655a139e58845c65bc4fb912ac0b369622fbc16182f66bb7cf95b3 | Added per-execution environment variables to the loopback command route. |
| 1.6 | sha256:fa26972026e9710aab6687a90ff1fb4a9fcd01adb120917fa2b0d5f2899bbdf0 | Added identity-bound cleanup of a consumed checkpoint. |
| 1.7 | sha256:3818d9888def5ba6aa9470c51a3787a5114042814b97e82166d0af5c0c96aee5 | Added host-local fork with a committed child identity. |
| 1.8 | sha256:808fa360e5a55aa579529c77855446e86052fda23319be920a43b7c8ef220d2c | Integrates encrypted suspension, host capacity reporting, and live autosizing with resident lifecycle operations. |
| 1.9 | sha256:08a30a24261d22a1753fc6aa8447ef4254443061284fb6830007f09f5f1f82d4 | Adds volume-bound checkpoint receipts and same-sandbox mounted restore with reconciliation after broker interruption. |
| 1.10 | sha256:73f27c226ab5927241f829bd3c99f262029bff8c9e5b0b41099946b5c31a9732 | Adds `GET /v1/prepared`: the platform reads each prepared Generation's vCPUs, boot memory, memory ceiling, disk and volume class, resolved as a launch would. |
| 1.11 | sha256:a7354b9626ea903ff9c243247ce4c55b14f830b471e97a58897d57ca623fb426 | Adds checkpoint transfer for off-host backup on the loopback host listener, platform tenant only: export one artifact raw, receive one artifact raw into an import stage, commit and abort the import. |
| 1.12 | sha256:e5089911157f648a95f9f35d47a523c6890bc6347a916b4efb7802b634486737 | Adds opt-in `ephemeral_writeback` and `huge_pages` fields to `POST /v1/sandboxes` for dedicated ephemeral compute workloads. |
| 1.13 | sha256:152096a5dce1bd47d28c28dd995f88270673d453d06c3d5ed15709baf1463987 | Adds optional `cpu_tier` (`shared` or `dedicated`) to `POST /v1/sandboxes` to disable opportunistic CPU bursting for dedicated-tier sandboxes. |
| 1.14 | sha256:665e3e83dafd63456138e2fcad67389065e5a00ff682271859aec952eae876db | Adds platform-only `POST /v1/prepared/generations` to verify and atomically publish (or locally compile, certify, and publish) prepared Generations into `SOMA_GENERATION_STORE`. |
| 1.15 | sha256:f86105f4c23a88df811558c51016c9b1d55f1301095ea47d97ecd5d617835752 | Adds opt-in `keep_alive` to `POST /v1/sandboxes` to disable the machine host's 30-minute idle shutdown ceiling for always-on sandboxes. |
| 1.16 | sha256:5af3cfe973ed3423cb1591780a2415a5dd9034db6e17aae9774b98416c1b8217 | Adds `eco` as a third `cpu_tier` value on `POST /v1/sandboxes` (`shared`, `dedicated`, or `eco`) to enforce low cgroup `cpu.weight = 50` for idle-burst eco sandboxes. |
| 1.17 | sha256:65235991b2a17e2e3b4f94d3abba85c77e846c39a619e11f89ea5bcaba4c9ca3 | Makes `GET /v1/capacity`, `POST /v1/prepared/prune` and `PUT /v1/prewarm` platform-only, and adds the refusals `sandbox_busy`, `connection_limit` and `request_timeout`, a per-tenant `runtime_busy`, and `resize_unavailable` and `unsupported_backend` on autosize (ADR 0115). |
| 1.18 | sha256:2ecdf3bbad610abfc5a2edd1558cecd63f32d36233bb70d465e744e834fc7b78 | Adds optional `require_prepared` to `POST /v1/sandboxes` with the refusal `409 prepared_pool_short`, and `revision` and `if_revision` on the prewarm routes with the refusal `409 revision_mismatch` (ADR 0090). It also carries the other additions of the same round, which their own sections and ADRs describe. Adds optional `rootfs_tar_sha256` and `reuse_existing` to `POST /v1/prepared/generations`, which a service before 1.18 refuses as unknown fields, and `oci_manifest_digest` to `PreparedSummary` on that route and on `GET /v1/prepared` (ADR 0094). Adds the retryable refusal `409 operation_in_progress` for a sandbox between two states (ADR 0091), and `result.cpu_tier` in the answer to a create that names `cpu_tier` (ADR 0092). Adds `GET /v1/sandboxes/{instance}/checkpoints`, `discard_checkpoints` and `retained_checkpoints` on `DELETE /v1/sandboxes/{instance}`, optional `shape` and `name` on restore and fork with the refusal `409 shape_not_recorded`, and the capture refusals `sandbox_paused`, `memory_plugged` and `volume_not_attached` (ADR 0093). Adds optional `turn_wait_ms` on the terminal routes with the retryable refusal `429 turn_busy`, a `result` carrying the captured output on `413 output_limit` and `504 guest_timeout` of a command, and `terminal` limits in `GET /v1/version` (ADR 0095). Adds `executable_digest` to `GET /v1/version` and `volume_store` to `GET /v1/capacity` (ADR 0100). Adds optional `keep_alive` to restore, fork and the suspension resume, and the refusal `422 prepared_not_offered` for a `require_prepared` create that a host never serves from its pool (ADR 0102). |
| 1.19 | sha256:9cefac07ec2531ad63f7824d45d49f25c213b8b20c01ef61d2be86e7de04bcff | Adds `GET /v1/checkpoints`, the checkpoints the caller keeps on this host with the disk space each takes, and optional `tenant_request` on `POST /v1/sandboxes/{instance}/checkpoints` with the refusals `403 checkpoint_count_exceeded`, `403 checkpoint_bytes_exceeded` and `409 checkpoint_tenant_unknown` (ADR 0119). Adds optional `flush_timeout_ms` to the same request, and `guest`, what the guest did around the capture, to its answer and to `GET /v1/sandboxes/{instance}/checkpoints` (ADR 0121). Answers a filesystem call that waited 25 seconds for its sandbox with the retryable `429 turn_busy` instead of leaving it to wait, and a suspension resume sent again under its own `operation_id` with the sandbox the first one started instead of `404 suspension_not_found`. Adds `size_class_gib` to the answers of a volume attach and a volume read, and `writes_lost` to the answer of a suspension (ADR 0118). |
| 1.20 | sha256:13a4ed347921c353f0ccebef5fb490a6bb5ea1897a6ef9eafc398d3a6535bc0f | Adds portable extra data volumes (`kind: "data"`, slots `0..=3`, `/dev/vdd..vdg`, `/mnt/volumes/0..3`) on `POST /v1/volumes/attach`, `POST /v1/volumes/detach`, `POST /v1/volumes/destroy`, `DELETE /v1/volumes/{volume}`, and `GET /v1/volumes/{volume}`. Adds optional `extra_volumes` (`ExtraVolumeSpec`) on `POST /v1/sandboxes` and `extra_volumes` on sandbox create/stop reports, `extra_volume_slots` on `GET /v1/prepared`, and `409 extra_volumes_attached` on checkpoint capture while extra data volumes are mounted. |

The upstream development branch numbered these additions 1.1 through 1.3 before integration.
The integrated API continues the resident lifecycle sequence and serves both sets of routes starting at 1.8.

## Surface

The surface of the current version, one fact per line: the API version, the envelope schema and keys, every route as method, path, and operation, and the fields of every request body that refuses unknown fields.
The digest in the table above is the SHA-256 of this block's text.

```text
api 1.20
envelope soma.api.v1 error operation receipt result schema status
route DELETE /v1/checkpoints/imports/{import} checkpoint.import.abort
route DELETE /v1/sandboxes/{instance} sandbox.destroy
route DELETE /v1/sandboxes/{instance}/network/egress/{window} sandbox.network.egress.close
route DELETE /v1/suspensions/{suspension} suspension.destroy
route DELETE /v1/volumes/{volume} volume.destroy
route GET /v1/capacity host.capacity
route GET /v1/checkpoints checkpoint.list
route GET /v1/prepared prepared.list
route GET /v1/prewarm prewarm.status
route GET /v1/sandboxes sandbox.list
route GET /v1/sandboxes/{instance} sandbox.get
route GET /v1/sandboxes/{instance}/autosize sandbox.autosize
route GET /v1/sandboxes/{instance}/checkpoints sandbox.checkpoint.list
route GET /v1/sandboxes/{instance}/network sandbox.network
route GET /v1/sandboxes/{instance}/resources sandbox.resources
route GET /v1/sandboxes/{instance}/tunnel/{port} sandbox.tunnel
route GET /v1/version service.version
route GET /v1/volumes/{volume} volume.read
route PATCH /v1/sandboxes/{instance}/resources sandbox.resize
route POST /v1/checkpoints/export checkpoint.export
route POST /v1/checkpoints/imports/{import}/commit checkpoint.import.commit
route POST /v1/prepared/generations prepared.publish
route POST /v1/prepared/prune prepared.prune
route POST /v1/sandboxes sandbox.create
route POST /v1/sandboxes/{instance}/checkpoints sandbox.checkpoint
route POST /v1/sandboxes/{instance}/checkpoints/discard sandbox.checkpoint.discard
route POST /v1/sandboxes/{instance}/commands sandbox.command
route POST /v1/sandboxes/{instance}/filesystem/chmod sandbox.filesystem
route POST /v1/sandboxes/{instance}/filesystem/exists sandbox.filesystem
route POST /v1/sandboxes/{instance}/filesystem/list sandbox.filesystem
route POST /v1/sandboxes/{instance}/filesystem/mkdir sandbox.filesystem
route POST /v1/sandboxes/{instance}/filesystem/read sandbox.filesystem
route POST /v1/sandboxes/{instance}/filesystem/read_range sandbox.filesystem
route POST /v1/sandboxes/{instance}/filesystem/remove sandbox.filesystem
route POST /v1/sandboxes/{instance}/filesystem/rename sandbox.filesystem
route POST /v1/sandboxes/{instance}/filesystem/stat sandbox.filesystem
route POST /v1/sandboxes/{instance}/filesystem/write sandbox.filesystem
route POST /v1/sandboxes/{instance}/filesystem/write_range sandbox.filesystem
route POST /v1/sandboxes/{instance}/fork sandbox.fork
route POST /v1/sandboxes/{instance}/network/egress sandbox.network.egress.open
route POST /v1/sandboxes/{instance}/pause sandbox.pause
route POST /v1/sandboxes/{instance}/restore sandbox.restore
route POST /v1/sandboxes/{instance}/resume sandbox.resume
route POST /v1/sandboxes/{instance}/stop sandbox.stop
route POST /v1/sandboxes/{instance}/suspend sandbox.suspend
route POST /v1/sandboxes/{instance}/terminal/close sandbox.terminal
route POST /v1/sandboxes/{instance}/terminal/open sandbox.terminal
route POST /v1/sandboxes/{instance}/terminal/read sandbox.terminal
route POST /v1/sandboxes/{instance}/terminal/resize sandbox.terminal
route POST /v1/sandboxes/{instance}/terminal/write sandbox.terminal
route POST /v1/suspensions/{suspension}/resume suspension.resume
route POST /v1/volumes/attach volume.attach
route POST /v1/volumes/destroy volume.destroy
route POST /v1/volumes/detach volume.detach
route PUT /v1/checkpoints/imports/{import}/memory checkpoint.import.receive
route PUT /v1/checkpoints/imports/{import}/overlay checkpoint.import.receive
route PUT /v1/checkpoints/imports/{import}/state checkpoint.import.receive
route PUT /v1/checkpoints/imports/{import}/workspace checkpoint.import.receive
route PUT /v1/prewarm prewarm.set
route PUT /v1/sandboxes/{instance}/autosize sandbox.autosize
body CheckpointBody operation_id(required) flush_timeout_ms tenant_request
body AutosizeBody enabled min_cpu max_cpu min_memory_mb max_memory_mb
body CheckpointCommitBody owner receipt absent tenant
body CheckpointExportBody owner receipt artifact
body ControlBody operation_id
body CreateSandboxBody image volume_id shape name instance_id operation_id ephemeral_writeback huge_pages cpu_tier keep_alive require_prepared network extra_volumes
body DestroyBody operation_id discard_checkpoints
body DiscardBody checkpoint_id(required) state_digest(required)
body ExtraVolumeSpec volume_id slot size_bytes read_only
body FilesystemBody path content recursive to offset length mode create shorten parents atomic operation_id
body NetworkBody egress windowed
body OpenEgressBody egress ttl_ms window_id dns
body ForkBody operation_id checkpoint_id instance_id image shape name keep_alive
body PrewarmSetBody targets if_revision
body PrewarmTarget reference count memory_mib
body PruneRequest keep apply keep_previous
body PublishPreparedRequest reference generation_id bundle_path bundle_archive_path bundle_archive_base64 oci_layout_path rootfs_tar_path rootfs_tar_sha256 reuse_existing vcpus memory_mib ceiling_mib disk_mib compiler_policy ttl_seconds
body ResourcesBody cpu_count memory_mb operation_id
body RestoreBody operation_id checkpoint_id image shape name keep_alive
body ResumeBody operation_id instance_id image keep_alive
body RunCommandBody executable arguments limits stdin env operation_id
body SuspendBody operation_id image retention_secs
body TenantRequestBody max_count max_bytes
body TerminalBody columns rows input wait_ms operation_id turn_wait_ms
```

## Pause

`POST /v1/sandboxes/{instance}/pause` accepts an empty body or an empty JSON object.
A successful response reports `paused` for the same instance, and a repeated pause has the same result.
The runner uses tenant ownership checks for `POST /api/v1/sandboxes/{id}/pause`.
A pause that the host could not complete within 15 seconds, because a virtual CPU or a disk of the host was slow to stop, is answered `503 pause_unavailable`, which is retryable, and the sandbox runs on ([ADR 0090](../../engineering/adr/0090-keep-alive-required-preparation-and-prewarm-revision.md)).
Before, the KVM host ended the sandbox after 2 seconds, with the same answer.
New guest commands receive `409` while the instance remains resident and can be inspected or destroyed.
Every 6 hours the host runs a paused guest for a moment, normally the time of one exchange, so that it does not end itself, and pauses it again.
The moment is as long as the guest takes to answer, at most two minutes, and longer when the host cannot stop a virtual CPU at once; the sandbox reads `paused` and refuses commands meanwhile ([ADR 0090](../../engineering/adr/0090-keep-alive-required-preparation-and-prewarm-revision.md)).

`POST /v1/sandboxes/{instance}/resume` accepts an empty body or an empty JSON object.
A successful response reports `running` for the same instance, and repeat resume has the same result.
The runner applies its tenant ownership check before forwarding a resume request.

A pause, a resume or a checkpoint capture answers `404 machine_not_found` when no machine is running for the sandbox on this host, which includes a stopped sandbox.
A restore or a fork that states no `shape` answers it when this host has no record of the source sandbox.
Before, the loopback routes answered `404 route_not_found` in these cases.

## Restore a stopped sandbox

`POST /v1/sandboxes/{instance}/restore` accepts `operation_id`, `checkpoint_id`, `image`, and optional `shape` and `name`.
The workload fields must identify the original admitted Generation, shape, and name.
From 1.18 a request that leaves `shape` or `name` out restores with the one the sandbox's record holds, and a request that states either is still held to it exactly ([ADR 0093](../../engineering/adr/0093-recorded-launch-shape-and-honest-checkpoint-lifecycle.md)).
A request that states no `shape` for a sandbox whose record holds none is answered `409 shape_not_recorded`.
The sandbox must have completed a stop and the checkpoint must belong to that sandbox.
A successful response reports `ready` for the same Instance after the worker has authenticated and proved command readiness.
Retry a completed restore with the same operation ID and checkpoint to get its original receipt.
A different operation cannot restore over a live sandbox.

A newly captured checkpoint with a mounted workspace includes `volume.bytes`, `volume.digest`, and `volume.volume_id` in its receipt.
Clients that will release a mounted sandbox for memory-preserving restore require API 1.9 before sending Stop.
Same-instance mounted recovery requires the recorded volume to belong to the stopped instance and be detached on the host's encrypted data mount.
The host stages the saved workspace, verifies the restored worker, and then attaches the restored backing under the same volume ID.
The prior backing retains writes made after the checkpoint and is available to the host's offline rollback transaction until the next restore of the same volume is staged: that removes the prior backing of every restore the host has noted as answered, whether or not the sandbox was started in between ([ADR 0063](../../engineering/adr/0063-portable-resident-recovery.md)).
A restore that was cut off before it answered is undone by the same request sent again, also after a stop or a `DELETE` that kept the checkpoints: the volume then holds the disk it had before the restore.
Until then the volume is left as the restore left it, whatever API version a request states.
A detach of it and an attach of it to the same sandbox answer `409 volume_requires_stopped_sandbox`, and a stop of the sandbox is refused with a `409` as well.
A create of the sandbox that names it answers `409 state_conflict`, and an attach of it to another sandbox `409 VolumeBusy`; neither changes anything.
Before, that create was refused only after the volume had been opened, and that attach was accepted, and the restore sent again was then answered as unfinished for good.
The prior backing of a restore that is not noted as answered, such as one that was cut off, stays on the host until the volume is destroyed, also after the volume has moved to another sandbox.
A restore that names a checkpoint which is not there is refused and leaves the sandbox stopped, so another of its checkpoints can be restored.
A `DELETE` that keeps nothing undoes such a cut-off restore too.
When the host's volume store cannot be asked, or cannot read or write its files, at that moment the `DELETE` is answered `409 VolumeBusy` with `retryable` true from 1.18, and `503 backend_unavailable` before, and the same `DELETE` sent again finishes it.
Before, a volume store that could not read or write its files, for example because its disk was full, was not asked again, and the restore stayed as it was.
A store whose files stay damaged keeps the sandbox until an operator acts, and [ADR 0063](../../engineering/adr/0063-portable-resident-recovery.md) says how.
A volume whose restore was cut off answers `409 VolumeBusy` until one of these requests, or a reboot of the host; before, it could answer that for good.
Older mounted checkpoints without a volume ID remain eligible for independent forks.

The authenticated runner accepts `POST /api/v1/sandboxes/{source}/fork` with a required `checkpoint_id` and optional `operation_id`, `image` and `shape`.
A `shape` left out is the one the source's record holds, or the runner's configured shape when the record holds none, and one that is stated must be exactly that shape.
An `image` left out is the one the runner launched the source from, which it knows only for a sandbox created, restored or forked since the runner started; for any other source it is the runner's configured image.
After a restart, a fork of a sandbox created with another `image` therefore has to state it ([ADR 0093](../../engineering/adr/0093-recorded-launch-shape-and-honest-checkpoint-lifecycle.md)).
On this route and on `POST /api/v1/sandboxes/{id}/restore`, a stated `image` is read as a create reads it, so the name the sandbox was created with is accepted, and so is an exact reference that the operator maps to no other image.
It returns the destination `sandbox_id` and launch receipt once the fork is ready.
Retry with the same operation ID and request on the same source to address the same destination.
The source may be active or stopped.
The request must use the source owner's bearer key and an isolated shape.

A fork, and a restore of a checkpoint, continue the programs that were running when the checkpoint was made.
The guest holds those programs from before the capture until the copy's kernel has a fresh random source, so two copies do not draw the same values from the kernel.
A checkpoint whose `guest.programs` is not `frozen` does not give that: its programs may already run in the moments before the refresh, and in two copies they can draw the same random values then.
A program that keeps a random generator of its own, seeded before the checkpoint, repeats its values in every copy until it is seeded again.
Create keys, tokens and identifiers that must be unique in a process started after the copy reports ready, or have the program seed its generator again then.

## What the guest does around a capture

A checkpoint stops the sandbox's programs for a moment, so that no copy runs one before it has random values of its own.
`POST /v1/sandboxes/{instance}/checkpoints` accepts an optional `flush_timeout_ms`, from 1 to 300000, from 1.19.
With it the guest first writes its files to its disks, for at most that long, while its programs still run, and the checkpoint is captured whether that worked or not.
Without it nothing is written out, as before.

The answer then carries `guest`, a note of what the guest did, for a request that states `soma-api-version` 1.19 or later or that names `flush_timeout_ms`.
Each entry of `GET /v1/sandboxes/{instance}/checkpoints` carries it for a request that states 1.19 or later.

- `programs` is `frozen` when every program stood still, `incomplete` when not all were seen to in time, `unsupported` for a guest agent that cannot do it, `no_answer` for a guest that did not answer in time, and `unknown` for a checkpoint without a note.
- `stopped_ms` is how long the programs of the running sandbox stood still, and is absent when they were not held or the guest did not confirm the release in time.
- `flush` is `not_requested`, `written`, `timed_out`, `failed`, `unsupported`, `no_answer` or `unknown`.
  Once a disk has refused a write, every later answer is `failed` for as long as that disk stays mounted, because the data may still be missing on it.

A slow or silent guest delays the answer by no more than about a minute and a half beyond `flush_timeout_ms`, and never refuses the checkpoint.
Sending the same `operation_id` again answers the checkpoint that was taken and its note, and writes nothing.
The note stays on the host: an export does not carry it, and an imported checkpoint answers `unknown`.
The export and import routes accept a receipt with `guest` and ignore that member.
`POST /api/v1/sandboxes/{id}/checkpoints` on the public runner takes the same field and answers `guest` beside `result`.
See [ADR 0121](../../engineering/adr/0121-hold-the-workload-around-a-checkpoint-and-write-its-files-on-request.md).

## Capture refusals and the list of published checkpoints

`POST /v1/sandboxes/{instance}/checkpoints` answers `409` for a capture the host refuses, and the code names the cause to a request that states `soma-api-version` 1.18 or later.
A request that states an earlier version, or no version, is answered `409 checkpoint_refused` for each of the three named causes, as those versions answered them.
`sandbox_paused` is a paused sandbox, `memory_plugged` is a guest that kept memory added after boot, and `volume_not_attached` is a declared durable volume that is not attached.
`checkpoint_refused` remains for a cause the host does not name, and is the only one of the four that a later attempt may not meet.
A machine whose holding process was built before 1.18 still answers `checkpoint_refused` for all four.
The public runner's `POST /api/v1/sandboxes/{id}/checkpoints` takes no version, and answers `409 checkpoint_refused` for all four; for the three named causes `error.details.cause` is `sandbox_paused`, `memory_plugged` or `volume_not_attached`.
Both routes answer the retryable `503 checkpoint_storage_unavailable`, and capture nothing, while the checkpoint root has less free space than the sandbox's memory and a reserve of 4 GiB; discard a checkpoint first.

`GET /v1/sandboxes/{instance}/checkpoints` answers `instance_id` and `checkpoints`, the receipt of every checkpoint the sandbox has published on this host, ordered by `checkpoint_id`.
Each entry is the receipt its capture answered, so a caller whose capture request timed out can record or discard what was published.
A sandbox with none, and a host with no checkpoint store, answer an empty list.
A service that has no way to list checkpoints answers `409 checkpoint_unsupported` here and to a destroy with `discard_checkpoints`, and leaves `retained_checkpoints` out of any other destroy.

## What a tenant keeps on this host

From 1.19 `GET /v1/checkpoints` answers every checkpoint the calling tenant keeps on this host, and the platform is answered those of every tenant ([ADR 0119](../../engineering/adr/0119-runner-refuses-what-it-ignores-and-reports-what-a-tenant-keeps.md)).
The result carries `checkpoints`, their `count`, and the sum of their sizes as `disk_bytes`.
Each entry has four members:

- `checkpoint` is the receipt its capture answered, as `GET /v1/sandboxes/{instance}/checkpoints` lists it, and is what a caller sends back to export, import or discard it.
- `disk_bytes` is the disk space it really takes now, in allocated blocks.
  The sizes in the receipt, `memory_bytes`, `overlay_bytes` and `volume.bytes`, are the full lengths of its files, holes and shared blocks included.
- `tenant` is the tenant it belongs to, or `null` for one whose tenant was never recorded, which only the platform sees.
- `tenant_requested` is true when the tenant asked for it.

Blocks that several checkpoints of one tenant share are counted once, at the oldest of them.
The size of a checkpoint can therefore grow when an older one is discarded, so a caller that bills reads the list again instead of keeping the first answer.
Blocks shared with the disk of a sandbox, or with a prepared image, count at the checkpoint.
A filesystem that cannot tell which blocks are shared reports each checkpoint in full.

From 1.19 `POST /v1/sandboxes/{instance}/checkpoints` accepts an optional `tenant_request`, which says that the tenant asked for this checkpoint.
It is an object with two optional numbers, the most the tenant may have asked for on this host: `max_count` checkpoints and `max_bytes` of disk space.
A number left out is no limit, and `{}` marks the checkpoint without limiting it.
A checkpoint captured without `tenant_request` is the platform's own work, for example for a pause or a fork, and counts against no limit.
So does one that was captured before 1.19.
A capture over the first limit answers `403 checkpoint_count_exceeded` and one over the second `403 checkpoint_bytes_exceeded`, neither retryable.
When the platform sends `tenant_request` for a sandbox this host has no owner record of, such as one the public runner created, the answer is `409 checkpoint_tenant_unknown` and nothing is captured.
The size of a checkpoint is known only once it is written, so one that turns out too large is captured, removed again and then refused.
Sending an `operation_id` again whose checkpoint is kept answers its receipt and counts nothing twice.
A checkpoint imported from off-host storage is not marked, so it counts against no limit on the host that received it.

## Destroy a sandbox that has checkpoints

`DELETE /v1/sandboxes/{instance}` accepts an empty body, or `operation_id` and from 1.18 `discard_checkpoints`.
A sandbox with a published checkpoint is stopped and its record and checkpoints are kept, so they stay restorable and forkable.
A fork from one is also served while the destroy is under way, and after one that was interrupted; a restore is refused until the end is recorded.
Whether it has one is decided once its machine is released, so a checkpoint that was answered while the destroy was under way is kept too.
Before, a checkpoint published after the destroy had listed them was deleted with the sandbox, although its caller had been answered `200`.
From 1.18 the answer carries `retained_checkpoints`, a list of `checkpoint_id` and `state_digest`; any entry means the sandbox was stopped and kept.
The `state` is `destroyed` in both cases.
Such a destroy does not wait for a running command: it releases the machine under the command, the command fails, and the stop is still recorded with the checkpoints kept ([ADR 0105](../../engineering/adr/0105-bounded-termination-waits-and-launch-settlement.md)).
It ends the machine as every other `DELETE` does, so it does not wait for the guest's writes as a stop does, and what the guest had not written to a durable volume can be lost; before, it was a graceful stop.
On the KVM host it meets the limit described under [Limits a caller can meet](#limits-a-caller-can-meet).
A host that cannot list the sandbox's checkpoints before the destroy stops and destroys nothing and answers a retryable `500 state_store_failure`: a listing that failed is never read as a sandbox with no checkpoints.
A listing that fails only after the machine was released gets the same answer, with the sandbox stopped and its record kept; repeat the request.
The member is absent when the host could not read its checkpoint store, or while files of a checkpoint whose discard began earlier are still on the host; an absent member never means nothing was kept.
With `discard_checkpoints` true the host discards every published checkpoint of the sandbox, finishes any discard of its checkpoints that an earlier request left part way, and then destroys it.
A discard that is not confirmed answers `503 checkpoint_discard_unconfirmed` and the sandbox is not destroyed; repeat the request.
The discards and the destroy are not one transaction: a destroy refused after the discards leaves the sandbox as it was, without its checkpoints, and repeating the request finishes it.
A checkpoint published between the discards and the release is kept and named in `retained_checkpoints`; repeat the request to discard it as well.
A destroy that kept checkpoints may be repeated with the same `operation_id` and `discard_checkpoints` true, and a new `operation_id` is accepted as well (ADR 0104).
A destroy that was interrupted part way is finished by any later destroy of the sandbox, whether or not a checkpoint was published before or since.
On the public runner nobody has to send one: a runner that restarts ends such a sandbox itself, counts it against its tenant until then, and answers its owner's `DELETE`; every other call that would use the sandbox itself is answered `404`, while a fork from one of its published checkpoints and the discard of one are still served ([ADR 0116](../../engineering/adr/0116-runner-project-scope-and-lifetime-ledger.md)).
A sandbox that another request is still ending when the runner recovers it is left to that request and keeps its own lifetime.
Before, that `DELETE` was answered `404` as well while the machine could still run.
Before, one that was interrupted was refused with `409 state_conflict` every time once the sandbox had a checkpoint, until its checkpoints were discarded.

## Discard a consumed checkpoint

The trusted host control plane can call POST /v1/sandboxes/{instance}/checkpoints/discard with the published checkpoint_id and state_digest.
It can do so after confirming that Restore succeeded or the sandbox no longer needs that checkpoint.
A matching request returns absent after the checkpoint files are removed and the storage directory is synchronized.
Repeat the same request after a lost acknowledgement.
The route is available on the host-local API and has no equivalent public runner route.

## Transfer a checkpoint to and from off-host storage

The trusted host control plane can move a published capture to its object store and back through four loopback routes that answer the `soma-platform` tenant only; any other tenant is answered `404 route_not_found` (ADR 0077).
POST /v1/checkpoints/export takes `owner`, the full capture `receipt`, and one `artifact` (`state`, `memory`, `overlay` or `workspace`), and answers the raw artifact as `application/octet-stream` with its exact `content-length` and the receipt's digest in `soma-artifact-digest`.
A body shorter than its `content-length` is a failed export, and the caller must discard it.
PUT /v1/checkpoints/imports/{import}/{artifact} receives one raw artifact with a `content-length` into a private import stage on the encrypted checkpoint root, and answers its `bytes` and `digest`.
The body may take one minute in all and one second more for each 256 KiB of its `content-length`, and a sender that sends nothing for a minute is cut off.
POST /v1/checkpoints/imports/{import}/commit takes `owner`, the full `receipt`, `absent` (true for an Instance this host does not hold) and, for an absent Instance, the owning `tenant`; it verifies every artifact against the receipt and publishes the checkpoint for a same-Instance restore.
The routes answer only a loopback peer; a receive that does not fit answers `507 insufficient_storage`, a new import beyond the host's cap `429 import_capacity`, and a second request on one import `409 import_busy`.
DELETE /v1/checkpoints/imports/{import} removes the stage and what it received.

## Fork from a checkpoint

The trusted host control plane sends POST /v1/sandboxes/{instance}/fork with the source checkpoint_id, the original image and shape, an operation_id, a distinct child instance_id, and the recorded source tenant name.
From 1.18 `shape` and `name` may be left out, and the child then takes the shape and name the source's record holds.
The source must have been created with a tenant name and the child must use the same isolated network shape.
The source can remain running.
The child's `/etc/hosts` keeps the workload's own lines, and only the line that names the source is replaced ([ADR 0106](../../engineering/adr/0106-a-command-ends-when-its-group-lets-go-of-its-output.md)).
A successful reply reports ready for the exact child instance.
When the checkpoint includes a durable volume, the child gets a copy of it, and the reply names that copy as a create does: `result.volume` with `volume_id`, `state` and `device` ([ADR 0058](../../engineering/adr/0058-resident-checkpoints.md)).
The member has no version gate, and the reply for a child without a durable volume does not have it.
A reply also leaves it out when the host could not be asked, or when a reboot has cleared the record of who owns the volume.
The `volume_id` is the first 16 bytes, in lowercase hexadecimal, of the SHA-256 digest of the text `soma.workspace.checkpoint.clone.v1` followed by the 16 bytes of the child's instance ID, so a caller whose reply did not name the volume can work it out.
A restore keeps the volume and its `volume_id`, and its reply does not name it.
Retry with the same values to recover the original receipt.

## A sandbox between two states

A sandbox whose record is between two states answers `409 operation_in_progress`, which is retryable, to a request that states `soma-api-version` 1.18 or later ([ADR 0091](../../engineering/adr/0091-unfinished-operations-answer-operation-in-progress.md)).
A request that states an earlier version, or no version, is answered as those versions answered the condition: `409 state_conflict` with `retryable` false.
Such a caller cannot tell an unfinished operation from a settled refusal, so a caller that reconciles a create must state 1.18.
A service that serves a minor below 1.18 refuses a request that states 1.18 with `400 api_version_unsupported` before any route runs, so a caller that states it reads `GET /v1/version` first, or handles that `400` by stating the minor the answer's `soma-api-version` header names.
The record is in that condition while a create is launching the machine, while a stop or a destroy is tearing it down, and, for filesystem and terminal calls only, while a command runs.
`GET /v1/sandboxes/{instance}`, the command route, the filesystem and terminal routes and `POST /v1/sandboxes/{instance}/stop` can answer it, and so can a create whose earlier interrupted launch could not be cleaned up.
A create repeated with the same request while its first launch is still running answers it too, and rolls nothing back; the same create sent again after the launch answered is replayed.
A create or a restore of an identity that another operation holds while the service has no record of it answers it as well.
So does a create, a restore or a start of a sandbox that has ended while another request still holds it: the launch waits up to 2 seconds for that request, which is reading or replacing the record or asking the host for a release that is still owed, and answers this code when it has not let go by then.
A command, a filesystem call and a terminal call sent during a launch are answered this way at once and do not wait for the launch.
The code does not say that a process is still working: a record a dead process left behind answers the same way.
On a create, a launch, a read or a `DELETE`, only `404 machine_not_found` means that the sandbox is absent.
A caller that gives up on a launch sends `DELETE /v1/sandboxes/{instance}`, which rolls back a launch that never finished and answers `404 machine_not_found` when there is nothing to destroy.
A `DELETE`, a stop or a suspension sent while the launch is still running waits for it, and is answered `429 turn_busy` when the launch has not answered within the 30 seconds a termination waits.
A request that does not state `soma-api-version` 1.18 or later is answered the retryable `500 state_store_failure` in its place.
It never rolls back a machine the host is still building.
A stop or a suspension so refused changed nothing, and the launch goes on.
A `DELETE` so refused has claimed the launch: the launch does not publish its machine, rolls it back, and its create or start is answered `409 state_conflict` with `retryable` false.
The same create sent again is answered `409 replay_unavailable`, a start sent again starts the stopped sandbox, and the same `DELETE` sent again records the destroy.
A claimed launch that could not roll back stays between two states and refuses every create and start with `409 state_conflict`, and the `DELETE` sent again rolls it back.
A sandbox that keeps checkpoints is answered as stopped by that `DELETE`, also when the service died during the start or the restore and nothing had claimed it.
That includes the restore of a checkpoint that was imported for a sandbox the host did not hold; before, its `DELETE` was answered `409 state_conflict` every time.
Such a sandbox then still lists as launching, and cannot be forked from, until the start that was claimed is sent again, which puts back what it was started from and is refused, or until its checkpoints are discarded with it.
A `DELETE` that gave up while the service has no record of the sandbox is answered `404 machine_not_found`; a create that had not yet written its record goes on.
For a request that states 1.18 or later, `409 state_conflict` means only a sandbox whose state is settled and forbids the operation.
The public runner's callers state no `soma-api-version`, so the `filesystem` and `terminal` calls it forwards are answered `409 state_conflict` for this condition.

## CPU tier

`cpu_tier` on `POST /v1/sandboxes` accepts `shared`, `dedicated` and `eco`, and an absent field launches as `shared`.
`dedicated` caps the machine at its allocation with no bursting.
`eco`, which 1.16 added, keeps the burst ceiling of a shared machine and takes a cgroup `cpu.weight` of 50 whatever its allocation, where the other tiers take 100 for each allocated vCPU, so it yields to its neighbours only while the host is contended ([ADR 0080](../../engineering/adr/0080-eco-cpu-tier-cgroup-weight.md)).
A word outside the three is refused with `400 invalid_input`, as `eco` was before it was added.
From 1.18 a create that names `cpu_tier` is answered with `result.cpu_tier`, the word it named, and a create that names none has no such member ([ADR 0092](../../engineering/adr/0092-eco-cpu-tier.md)).
The member shows that the service read the field and admitted the launch with that tier.
It is not a reading of the machine's cgroup: a host with no cgroup leaf for the machine, or a kernel without `cpu.weight`, accepts the tier, writes nothing and still answers the word.
A create repeated with the same `operation_id` and with `eco` added or removed is refused with `409 state_conflict`, so the answer never names an eco tier the running machine was not launched with ([ADR 0101](../../engineering/adr/0101-eco-tier-is-part-of-the-launch-request.md)).
A repeat that changes between `shared` and `dedicated` is still answered as the first launch, with the word the repeat named.
A sandbox with a volume that was created as `eco` starts again only when the start names `eco`.
One that a service at 1.16 created as `eco` is on record without its tier: it starts again only when the start names another tier or none, and is refused with `409 state_conflict` when the start names `eco`.
A restore, a fork and a resume from a suspension launch at the shared tier.

## Keep a sandbox alive and require a prepared machine

`POST /v1/sandboxes` accepts two optional booleans, both `false` when absent: `keep_alive` from 1.15 ([ADR 0079](../../engineering/adr/0079-keep-alive-and-jailed-host-liveness.md)) and `require_prepared` from 1.18 ([ADR 0090](../../engineering/adr/0090-keep-alive-required-preparation-and-prewarm-revision.md)).
A caller that sends either names the version that added it in `soma-api-version`, so an older service answers `400 api_version_unsupported` instead of refusing an unknown field.

`keep_alive` set to `true` asks the host not to end the machine for idleness.
Without it a machine that receives no request for 30 minutes is ended by its host, and any request that names the sandbox, an inspection included, starts the 30 minutes again.
The host first asks the guest to write its files to its disks, for up to 90 seconds, and then ends the machine whether or not the guest has answered ([ADR 0122](../../engineering/adr/0122-last-writes-before-an-unasked-end-and-a-volume-locked-before-its-machine.md)).
With it the machine ends when it is stopped or destroyed, when its guest ends, or when its host process or its jailed worker dies.
A jailed sandbox whose machine ended because a file, terminal, pause, resume, resize or checkpoint exchange failed inside it reads `stopped` with the reason `machine_lost`, as after a crash; the first read may still answer `503 backend_unavailable`.
A jailed sandbox whose worker runs but gave its host no usable answer in time may still serve its network, so a read is refused with `503 backend_unavailable` and ends nothing, where it used to end the machine and read as `machine_lost`.
Such a sandbox serves no further request: each is refused with a `503`, never as not found, except that closing its egress window still works, and its caller ends it with a stop or a `DELETE` ([ADR 0090](../../engineering/adr/0090-keep-alive-required-preparation-and-prewarm-revision.md)).
The field is not stated back in the answer, and a service that accepts it honours it.
No record holds the field, so it covers only the machine the request starts.
`POST /v1/sandboxes/{instance}/restore`, `POST /v1/sandboxes/{instance}/fork` and `POST /v1/suspensions/{suspension}/resume` each start a new machine host and accept the same optional `keep_alive` from 1.18, `false` when absent ([ADR 0102](../../engineering/adr/0102-required-preparation-refusals-and-keep-alive-on-relaunch.md)).
A restore, a fork or a resume that leaves it out returns the machine to the 30 minute idle ceiling, whatever its create asked for, so a caller that keeps a sandbox alive states the field on each of them.
A sandbox with a volume that is stopped and started again by a create is kept only when that create states the field, and it may state it whether or not the first create did.
A guest that reboots is started again by the same machine host and stays kept, on a new root disk of its Generation.
Its network is asked for again, also after the host's network profile was changed while it ran.
If the host's network broker cannot give it one at that moment, a sandbox whose create asked for a network is not started again: it reads `stopped` with the reason `machine_lost`, and a workspace that is not a volume is deleted.
One whose create stated no egress is started again without a network, and no answer says so ([ADR 0083](../../engineering/adr/0083-network-ledger-retention-and-port-records.md)).
A guest that reboots is one asked to by `reboot`, `shutdown -r` or a signal to its init.
A machine that resets for any other reason is not started again and reads `stopped` with the reason `machine_lost`: its guest kernel crashed, an exchange with its guest failed, or a program made the `reboot` system call itself instead of asking init.
A sandbox that was restored, forked or resumed is not started again, because its saved disk would be missing: its host releases the machine, and the sandbox reads `stopped` with the reason `machine_lost` ([ADR 0090](../../engineering/adr/0090-keep-alive-required-preparation-and-prewarm-revision.md)).
A sandbox that is started again has the volume it has at that moment, not the one its create named.
If the volume was detached while the sandbox ran, or the host's volume store does not confirm that the sandbox has it attached, the machine is not started again and the sandbox reads `stopped` with the reason `machine_lost` ([ADR 0098](../../engineering/adr/0098-volume-destroy-names-its-instance-and-launch-ownership-switch.md)).
The store is given up to 120 seconds in all to confirm it and to check and open the volume, and is asked again within that time while it answers that the volume is busy.
A check of another volume on the host does not count against that; before, one that took longer than 10 seconds could lose the machine.
The sandbox answers no other request until the restart is over, and a request that waited 120 seconds for it is refused and may be sent again.
The volume keeps its data.
A create of the same identity boots a lost sandbox again, also when it was lost while a command ran, which used to be refused with `409 state_conflict` ([ADR 0091](../../engineering/adr/0091-unfinished-operations-answer-operation-in-progress.md)).
The public runner's restore route refuses the field with `400 invalid_input`, as its create does not accept it.
A create repeated with the same `operation_id` and with `keep_alive` added or removed is refused with `409 state_conflict` while the first machine runs, so a `201` is never the answer for a machine that was not launched as the repeat asks.
A sandbox may go without any request for as long as it is kept: its host asks the guest something small of its own every 6 hours, which is no activity of the caller and renews no idle limit.
A sandbox whose guest does not answer within two minutes reads `stopped` with the reason `machine_lost`.
A request that arrives while the host waits for that answer is served after it.
None of this holds for a sandbox held by a machine host of an earlier build, until it is launched again: when 24 hours pass without a request that reaches its guest, such as a command, its guest resets it.
One started by a create then comes back on an empty root disk, as it does after a reset for any other reason, and any other reads `stopped`, so until then it needs one such request a day, which an inspection is not.

`require_prepared` set to `true` refuses the create unless a prepared machine serves it.
A host whose pool has no machine ready for the shape refuses with `409 prepared_pool_short` and `retryable` true: the pool refills on its own, so the same host may serve the request later and another host may serve it now.
That refusal counts as `claimed_miss` for the shape in `GET /v1/prewarm`.
A host that never serves the request from a pool refuses with `422 prepared_not_offered` and `retryable` false, and counts nothing, because no pool was asked ([ADR 0102](../../engineering/adr/0102-required-preparation-refusals-and-keep-alive-on-relaunch.md)).
That is every create on the Docker and macOS backends, which keep no prepared machines, and on KVM a create that sets `huge_pages` or that names `volume_id` on a host with no jail.
Repeating it on the same host is refused the same way; a host with a jail may serve the volume case, and dropping `require_prepared` serves it on demand.
Either refusal built nothing and leaves no record, so there is no machine to destroy, and the create can be sent again with the same `instance_id` and the same `operation_id`, with `require_prepared` or without it.
A `201` to a create that set the field always carries `receipt.preparation` equal to `prepared_worker`.
That holds for a repeated `operation_id` too: a repeat that sets the field when the machine the first request launched was built on demand is refused with `409 state_conflict` and the machine is left running.
A create without the field is served on demand when the pool has no machine for its shape, and answers `201` with `receipt.preparation` equal to `on_demand`.

## Replace the prewarm set only if it has not changed

`GET /v1/prewarm` and the answer to `PUT /v1/prewarm` carry `result.revision`, an opaque string that names the desired set (ADR 0090).
It changes when a target, a count or the source of the set changes, and holds still while machines are built and claimed.
`PUT /v1/prewarm` accepts an optional string `if_revision` beside `targets`.
When it is present the set is replaced only while its revision is still that value.
Otherwise the answer is `409 revision_mismatch` with `retryable` false and `result.revision` holding the current revision, and nothing changed.
A writer reads the set, builds its replacement, sends it with the revision it read, and on `409 revision_mismatch` reads again.
A `PUT` without `if_revision` replaces the set whatever it is.

## Name a sandbox's network and open an egress window

From 1.18 the loopback listener serves the `network` object and the egress window routes the public runner serves ([ADR 0096](../../engineering/adr/0096-egress-windows-on-the-loopback-listener.md)).
The answers are in the loopback envelope: every member named below is under `result`, where the runner answers the same member at the top level of its body.

`POST /v1/sandboxes` accepts an optional `network` object with a required `egress` of `denied`, `internet` or `unrestricted`, and an optional `windowed` that defaults to `false`.
When the object is present it replaces the network of `shape.capabilities`, so a create that needs a policy these three words cannot state leaves the object out.
`windowed` is accepted only with `denied`, and asks for a sandbox that starts denied and holds a broker bundle a window can later open.
The Docker and macOS backends hold no bundle and refuse such a create with `501 unsupported_backend`, as they refuse one that names `volume_id`; earlier builds started a sandbox without the bundle and answered `201` ([ADR 0108](../../engineering/adr/0108-local-suspension-custody-sealed-checkpoints-and-the-docker-contract.md)).
An unknown key, an unknown `egress` word, and `windowed` beside any other egress are refused with `400 invalid_input`.
A create that named a network states it back in `result.network` as `egress`, and `windowed` set to `true` when it was asked for.
A host that cannot serve the network refuses the launch, so the member is never present for a network that is not in force.
A launch that asked for a network and failed because the host's network broker could not do its own work is refused with `503 backend_unavailable`, and with `503 capacity_exhausted` when the broker has no address left.
The first is also the answer while the host and its broker are configured with different network profiles, which an operator has to correct, and when the host process had no descriptor left to ask the broker with.
Earlier builds launched under the first of these and answered the second with `501 unsupported_backend`.
Earlier builds of the loopback listener answered the other failures of the broker and an exhausted pool as a rejected workload, a `400` that blamed the request ([ADR 0083](../../engineering/adr/0083-network-ledger-retention-and-port-records.md)).
A runner create that waits for its sandbox and named a network only the broker can give answers the first with `409 egress_unavailable`, which is not retryable, and the second with the retryable `503 SOMA_FAST_LANE_UNAVAILABLE`.
Earlier builds of the runner answered the `409` to both, so only the answer of a broker with no address left has changed there.
A runner create that answers before its launch is done reports either failure as `503 SOMA_FAST_LANE_UNAVAILABLE` to the calls that follow it.

`POST /v1/sandboxes/{instance}/network/egress` opens a window with `egress` set to `internet`, `ttl_ms` from 1 to 900000, a `window_id` of 1 to 64 letters, digits, `-`, `_` or `.`, and an optional `dns` that defaults to `true`.
It answers `200` only after the host has put the rules in force, with `instance_id`, `window_id`, `egress`, `dns`, `changed` and `expires_at`.
The same `window_id` asked again is the same window: it answers `200` with `changed` set to `false` and extends nothing.
A window whose `ttl_ms` has run out is not answered as open, even before the service has closed it: an open asked then has the host deny first, and opens a new window only once the host has confirmed the deny.
A failed open closes the sandbox again before it answers.

`DELETE /v1/sandboxes/{instance}/network/egress/{window}` closes the window and answers `instance_id`, `window_id`, `egress` set to `denied`, `closed` set to `true`, and `changed`.
It asks the host to deny every time it is called, so it is safe to repeat.
A close that is not answered `200` leaves the egress possibly open, and the service keeps asking the host until it confirms.

`GET /v1/sandboxes/{instance}/network` answers `instance_id`, `base`, `current`, `window_id` and `expires_at`.
`base` is the `egress` and `windowed` the create named, and is null for a sandbox whose create named no network or that this process did not create and found holding no bundle after a restart.
A restore keeps it, except for a sandbox created `windowed`, whose `base` is null from then on.
It is the service's record and not a reading of the kernel, so a null `base` proves nothing about the sandbox's egress.
A create that replaces a machine that was lost makes a window of the old machine due at once, and this read can show that window for about a second more.
A suspension that ends the sandbox ends its record too, also when the suspension store then refuses it, and leaves the record of a sandbox created under the same identity meanwhile ([ADR 0096](../../engineering/adr/0096-egress-windows-on-the-loopback-listener.md)).

The service asks the host to close a window when its `ttl_ms` runs out, whether or not the caller returns, and keeps the window on record and keeps asking until the host confirms.
The close does not wait for a command the sandbox is running: the machine host answers it on a second socket.
A machine host started by a build before that socket existed answers a close only when the running command has ended, so on such a host a window that runs out during a command stays open until then.
A restart of the service asks every sandbox on the host to deny before it closes anything else, because the service's timers ended with the previous process.
Between the end of one process and the start of the next, no window is closed at its own `ttl_ms`.
The machine host closes it by itself fifteen minutes after it was opened, which is the longest `ttl_ms` a caller may state; a machine host started by an earlier build holds no such timer.
A restart of the host's network broker closes every open window and leaves the sandbox running, and its windows can be opened and closed and its tunnels dialled afterwards as before; earlier builds answered `409 egress_not_active` and a tunnel `404` until the sandbox was launched again.
That also holds when the restart changed the broker's resolvers, protected ranges or lease plan; after a change of its uplink a window opens but carries no traffic until the sandbox is launched again.
A sandbox whose network that restart could only cut off is refused both until it is launched again ([ADR 0083](../../engineering/adr/0083-network-ledger-retention-and-port-records.md)).
None of this was observed on a KVM host.

| Status and code | Meaning | Retryable |
| --- | --- | --- |
| `409 egress_not_windowed` | The sandbox holds no bundle whose rules can be changed. | No |
| `409 egress_window_open` | Another window is open on the sandbox. | No |
| `409 egress_window_opening` | Another request is opening this window or changing this sandbox's egress. | Yes |
| `409 egress_window_mismatch` | The close names a window other than the one that is open. | No |
| `409 egress_not_active` | The sandbox's network is not active yet. | Yes |
| `502 egress_flip_failed` | The rules could not be put in force. | No |
| `503 egress_unavailable` | The host that holds the sandbox could not be reached. | Yes |
| `404 machine_not_found` | No machine is running for the sandbox on this host. | No |

## Destroy a durable volume

The identity of a sandbox stays with its tenant for as long as the service has a record of the sandbox, which is about ten minutes after it was destroyed or its launch failed, and for as long as a volume of that tenant is bound to it.
Until then it is refused to every other tenant.
An identity that a request could not give back at once is given back by a sweep that runs every minute, or by a later one when the host daemon does not answer or the host has very many sandboxes ([ADR 0055](../../engineering/adr/0055-release-terminal-machine-records.md)).
An identity that a request is still working on is not given back, also when that request went to another service on the same state root.
That holds between services of this build only: stop an older service before this one starts on its state root.
`POST /v1/volumes/destroy` erases the volume's data, so its `instance_id` must be the instance the volume is bound to.
A request that names any other instance answers `409 VolumeInstanceMismatch`, is not retryable, and changes nothing.
It is distinct from `409 VolumeBusy`, which is a volume a machine still holds.
The daemon answers success for a volume that is already gone, whatever instance the request names, and the platform is told so.
A tenant is not: its first accepted destroy ends its ownership of the volume, so a repeat after a lost answer answers `404 VolumeMissing`.
A tenant can read that answer as the destroy having happened only while the host has not rebooted, because a reboot can lose the record of the owner of a volume that still exists.
After a reboot, attach the volume again before destroying it.
While the host's volume root is not on its encrypted data mount, a destroy of a volume the host does not find is answered `409 VolumeEncryption`, because the volume may be on the disk that is not mounted.
A destroy and an attach of one volume that arrive together are served one after the other, at one service or at two services on one state root.
The check is made by `soma-hostd`; [ADR 0098](../../engineering/adr/0098-volume-destroy-names-its-instance-and-launch-ownership-switch.md) records it.
Before that change the route deleted the volume whatever instance the request named.

The volume routes need `SOMA_HOSTD_SOCKET`.
A host that sets `SOMA_HOSTD_LAUNCH_OWNERSHIP=off` beside it serves them without registering its launches with the daemon.
A host that sets the socket alone is unchanged: it still registers every launch with the daemon, so a daemon with an empty pool refuses every create there.
A deployment that wants the volumes only must add the variable to the same unit or drop-in.
`soma-hostd` settles its ledger before it serves, so `soma-api` waits up to 60 seconds for that socket at its start and binds its listener afterwards.
A daemon that still does not serve then stops the start with exit status 69, as before.

## Who may use a durable volume

A volume belongs to the tenant whose attach the host accepted, and that tenant alone may detach, destroy or read it or create a sandbox with it ([ADR 0053](../../engineering/adr/0053-durable-data-volume.md)).
The volume a fork makes for its child belongs to the tenant that sent the fork, without an attach.
A fork that cannot record that tenant is refused before it begins: with the retryable `503 volume_transport` when the volume store does not answer within 30 seconds, with the retryable `503 ownership_unavailable` when the record cannot be written, and with `409 VolumeBusy` when the volume is recorded as another tenant's or is on the host for another sandbox.
A fork into a child whose volume another fork is still copying is refused as busy too, as described below.
A fork that fails removes that volume once its machine is gone.
The volume stays, and its tenant can destroy it, when the machine is not proven gone, when the process that holds the machine was killed, or when the sandbox already ran and its launch was then undone.
A copy whose fork was cut off can still be under way after the fork has failed, and a destroy or a read of it is answered `409 VolumeBusy` until it has ended.
An attach by another tenant answers `409 VolumeBusy`.
An attach may name a larger `size_class_gib` than the volume has; it is accepted, and the volume keeps its size, because a volume is never resized.
From 1.19 the answers of an attach and of `GET /v1/volumes/{volume}` carry `result.size_class_gib`, the size the volume has ([ADR 0118](../../engineering/adr/0118-waiting-requests-that-end-and-answers-that-say-what-happened.md)).
An attach whose volume the host then does not describe is still answered `200` and leaves the field out, and a read tells it later.
A request that states an earlier version or none is not sent the field.
An attach, a detach, a destroy or a read of a volume waits while that volume is checked, and not while another one is ([ADR 0053](../../engineering/adr/0053-durable-data-volume.md)).
An attach that creates a volume also waits while the host creates another one, so that each is admitted on the free space the one before it left.
An attach and a destroy of one volume are also served one at a time, whichever service on the host receives them, so a repeat waits for the request before it.
Each of those waits ends after 60 seconds with `409 VolumeBusy`, whatever API version the request states; nothing was changed then, and the same request can be sent again.
A host whose volume root lacks the room to copy the disk of a checkpoint and keep its reserve refuses the restore or the fork before it copies, with the retryable `503 capacity_exhausted`, whatever API version the request states.
A restore or a fork of a checkpoint whose workspace was a scratch disk, not a volume, is copied without the volume store, and answers the same when the host's disk fills up during that copy; before, that was `503 backend_unavailable`.
A restore or a fork that the volume store refuses as busy is answered `409 VolumeBusy` with `retryable` true to a request that states `soma-api-version` 1.18 or later, and `503 backend_unavailable` with `retryable` false, as before, to every other one.
The launch has failed, and the host may have copied the whole disk before it refused, so neither the refusal nor a repeat is always quick: a fork that is sent again states a new `operation_id`.
A volume store can also be busy for longer, for example when the child sandbox already owns a volume, so a caller bounds how often it asks again.
Earlier builds answered both conditions as `503 backend_unavailable`.
After a restart of the host daemon during a check, the volume can answer `409 VolumeBusy` until that check has ended.
An attach of a volume that a running machine holds answers `409 VolumeBusy` as well, also for the sandbox that owns it; before, that answered `409 VolumeFsckFailed`.
One that names a sandbox of another tenant is answered `404 machine_not_found` before the volume is looked at.
Until an attach has been accepted, its tenant is answered `404 VolumeMissing` on the other volume routes and on a create that names the volume.
An attach that answers `503 ownership_unavailable` may have attached the volume; repeating it records the owner.
The service's record of the owner does not survive a reboot of a host that keeps its state directory in memory, and the tenant's next attach writes it again.
An attach refused with `VolumeFsckFailed` or `VolumeRepairRefused` writes it too when the volume exists, because the daemon answers those only to the volume's own tenant, so a volume too damaged to attach can still be destroyed.
A volume whose own record on the host cannot be read answers `409 VolumeBusy` to every attach, its own tenant's included, until an operator has restored the record.
A stop or a `DELETE` of a sandbox detaches the volume it ran with only when the caller owns the volume or is the platform, and a stop names no other volume in its answer.

## Suspend a sandbox and resume it

`POST /v1/sandboxes/{instance}/suspend` answers `suspension_id`, `expires_unix` and `sealed_bytes`, and the sandbox has ended.
From 1.19 the answer also carries `writes_lost`: `true` when the host's disk refused writes of the sandbox since its machine started, most often because the disk was full ([ADR 0118](../../engineering/adr/0118-waiting-requests-that-end-and-answers-that-say-what-happened.md)).
The suspension has succeeded all the same and the Suspension can be resumed; what was refused is missing from its disk, and files written last before the suspension are the likeliest to be affected.
`false` says that the machine host reported none, which one started by a build before 1.19 never does.
A request that states an earlier version or none is not sent the field.
The host may not have confirmed the release of everything the sandbox held, which the answer does not say.
The caller has nothing to do for it: the service asks the host again when it retires the sandbox's record, first about ten minutes after the sandbox ended and then every minute, and keeps the record until the host confirms or answers that it holds nothing of the sandbox.
The machine host that can name what is owed leaves by itself after ten minutes, so by the first of those requests it has usually left, and what it could not release may then stay on the host ([ADR 0096](../../engineering/adr/0096-egress-windows-on-the-loopback-listener.md)).
A stop or a `DELETE` of the sandbox asks at once, and fails while the host does not confirm.
A create, a resume or a fork into the same identity asks as well, which can take up to 120 seconds, and while the host does not confirm it is answered `409 operation_in_progress`, or `409 state_conflict` when the request states no API version from 1.18 on.
The record of a suspended sandbox with published checkpoints, and of one whose command took its machine down, is kept until they are discarded, so its owner can still list and discard them ([ADR 0055](../../engineering/adr/0055-release-terminal-machine-records.md)).
A create that takes the identity of such a sandbox and fails does not change that, and a `DELETE` after it keeps the checkpoints as that of any sandbox that has some; before, the owner could be forgotten and the checkpoints stayed on the host.
A sandbox that cannot be suspended is answered `501 unsupported_backend` and runs on: one in a jail, one that was cold booted or launched from a checkpoint, one that is paused, one created with `network.windowed`, one whose guest does not give back the memory it was resized to above what it started with, and one whose Generation declares a volume, whether or not its launch named one ([ADR 0034](../../engineering/adr/0034-per-sandbox-state-and-suspension.md)).
A sandbox created with `network.windowed` was suspended before, and what resumed from it could not open an egress window.
That still holds for a sandbox whose machine host was started by such an earlier build, until the sandbox is launched again.
A paused sandbox stays paused.
The service takes a resized sandbox back to its starting memory before it suspends it, and asks for the earlier size again when the sandbox was not suspended.
A service that stops while the suspension is at work asks for it when it runs again, and a machine that does not answer is asked again until it does.
Until then the sandbox may have less memory, which `GET /v1/sandboxes/{instance}/resources` shows.
What the owner sets on the same service while the suspension is at work stands: after a `PATCH .../resources` that names `memory_mb` the service asks for that size and not the earlier one, unless that change was refused, and a range set or turned off through `PUT .../autosize` stays as it was set.
Automatic sizing changes nothing while the suspension is at work, and `GET .../autosize` still shows the range.
A guest that does not take that memory again is left with less, which `GET /v1/sandboxes/{instance}/resources` shows, and an earlier resize it had not finished is not taken up again.
The same request sent again with the same `operation_id` is answered with the same values while the Suspension is held and the service keeps the record of the ended sandbox, which it does for about ten minutes ([ADR 0108](../../engineering/adr/0108-local-suspension-custody-sealed-checkpoints-and-the-docker-contract.md)).
After that a tenant's repeat answers `404 machine_not_found`, although the Suspension may still be held, and the platform's answers `409 state_conflict` while it is.
A caller that left `operation_id` out cannot repeat it, because the service draws one for each request.
A repeat, or any other suspension of the same sandbox, sent to the same service while the first request is still at work is refused at once, as a suspension that could not get the sandbox is under [Limits a caller can meet](#limits-a-caller-can-meet).
When the first request went to another service on the same host, the repeat may wait for the sandbox's machine host before it is refused.
A repeat of a Suspension that expired answers `410 suspension_expired`, and one of a Suspension that is no longer held answers `500 suspension_store_failed`, which says `retryable` true although no repeat changes it.
A host that cannot store what it read of the sandbox tries again for about five seconds, and a failure that lasts longer answers `500 suspension_store_failed` with the sandbox and its state lost ([ADR 0034](../../engineering/adr/0034-per-sandbox-state-and-suspension.md)).
A host whose suspension store has no usable key of its own refuses a suspension with the same code before it ends the sandbox, which runs on.
A host that requires an encrypted disk for that store refuses a suspension, and a resume, in the same way while the store is on another; the Suspension is kept.
So does one whose key file can be read or written by its group or by others or belongs to another user, one that cannot read its processor's description, and one whose store has less free than twice the sandbox's memory and storage together ([ADR 0034](../../engineering/adr/0034-per-sandbox-state-and-suspension.md)).

`POST /v1/suspensions/{suspension}/resume` starts one sandbox from a Suspension, once ([ADR 0105](../../engineering/adr/0105-bounded-termination-waits-and-launch-settlement.md)).
The `operation_id` and `instance_id` of another launch, a resume of another Suspension included, are refused with `409 state_conflict`, and the Suspension is kept.
A resume that the host could not carry out, for example because its disk is full, answers `500 suspension_store_failed`, and the Suspension is kept and can be resumed again.
A resume on a host that reports another processor than at the suspension answers `409 suspension_other_host`, also when a kernel or microcode update changed what the same processor reports, and the Suspension is kept ([ADR 0034](../../engineering/adr/0034-per-sandbox-state-and-suspension.md)).
A Suspension with a sealed member that does not verify or is missing is destroyed instead, and answers the same code once and `404 suspension_not_found` after that.
One whose header or own key is damaged is kept and answers `500 suspension_store_failed` to every resume, which says `retryable` true although no repeat changes it.
Its owner can discard it when only the key is damaged, and it is destroyed when it expires.
One whose header is damaged never expires, answers its owner's `DELETE` with the same code, and only the platform can discard it.
A discard of a Suspension that is still being sealed is refused with `409 resource_conflict`.
A discard answered `500 suspension_store_failed` is sent again until it answers `200`, or `404 suspension_not_found`, after which nothing opens the Suspension any more; until then it may still be there, and a resume of it answers the same `500` once its key is removed.
The resumed sandbox has no open terminal: a suspension ends the shell of the one that was open, and the program in its foreground unless that ignores a hangup, while what runs in its background and every other process goes on ([ADR 0034](../../engineering/adr/0034-per-sandbox-state-and-suspension.md)).
A terminal call after the resume needs a new `terminal/open`, and output the old terminal had not delivered is lost.
The resumed sandbox's `/etc/hosts` keeps the workload's own lines, and only the line that names the suspended sandbox is replaced ([ADR 0106](../../engineering/adr/0106-a-command-ends-when-its-group-lets-go-of-its-output.md)).
A resume that answered has spent its Suspension, and a resume of it under another `operation_id`, or under none, answers `404 suspension_not_found`.
The same request sent again with the same `operation_id` is answered `201` with the sandbox the first one started, when it states `soma-api-version` 1.19 or later ([ADR 0118](../../engineering/adr/0118-waiting-requests-that-end-and-answers-that-say-what-happened.md)).
The host remembers that for 24 hours, and for the last 1024 Suspensions that were resumed on it.
A repeat that states another `instance_id` than the first one's sandbox, one of another tenant, and one whose sandbox has ended since answer the same `404`, as every repeat does to a request that states an earlier version or none.
A caller that leaves `operation_id` out cannot repeat its resume, because the service draws one for each request.
A resume whose answer was lost while the Suspension is still held is sent again with the same `operation_id`, and with the same `instance_id` when it stated one; from 1.19 on one that stated none takes up the sandbox the first request was launching.
It starts no second sandbox over a record that says the first one ran: the exact request is replayed while that record is active, and anything else is refused with `409 state_conflict`.
A resume whose machine ran and was not published leaves the Suspension in use: every other resume of it is answered `409 resource_conflict` until it is discarded or expires.

## Host-wide routes

`GET /v1/capacity`, `POST /v1/prepared/prune` and `PUT /v1/prewarm` read or change what every tenant on the host shares, so they answer the `soma-platform` tenant only.
Any other caller receives `403 platform_only`.
Before 1.17 these three answered every identified caller; [ADR 0115](../../engineering/adr/0115-platform-only-host-routes-and-admission-refusals.md) records why that changed within the major and what to change first.
`POST /v1/prepared/prune` also refuses the Generation of every Suspension that has not expired or expired less than about an hour ago, as `has_instances` with the Suspension's identity in `detail`, and removes nothing while a Suspension is being sealed or cannot be read ([ADR 0054](../../engineering/adr/0054-release-prepared-generations.md)).
`GET /v1/prewarm` stays open to every identified caller.
Its answer is the same for every tenant and describes the whole host: the memory budget and what is committed of it, every target with its image reference, Generation and memory, the counts of machines prepared, claimed and missed for each, and under `uncovered_demand` the image reference and memory of launches that no target covered.
A machine that was prepared and whose process has ended is not counted as prepared, and `last_failure` of its target then says that it ended until a later build succeeds ([ADR 0052](../../engineering/adr/0052-runtime-prewarm-targets.md)).
A tenant can therefore read which images the host keeps warm and which images other tenants launch there, with how often.
That is a known limit and waits for a decision, which ADR 0115 and the pending decisions list record.

From 1.18 `GET /v1/capacity` carries `volume_store`, what `soma-hostd` says about taking a new durable volume ([ADR 0100](../../engineering/adr/0100-host-facts-are-read-from-the-running-service.md)).
It is an object of `encrypted`, `available_mib`, `reserve_mib` and `accepts_new_volumes`.
`available_mib` leaves out what the restores, forks and imports under way may yet write to the root.
`accepts_new_volumes` is true when the volume root is on the host's encrypted data mount and is not below its reserve, which is what an attach that creates a volume checks.
`available_mib` is `null` when the daemon could not measure the root, and the daemon does not refuse a create for that.
`volume_store` is `null` when `SOMA_HOSTD_SOCKET` is not set, when the daemon cannot be reached, when it does not answer within one second, and when it was built before it could answer, so a caller reads `null` as not known.

`GET /v1/prepared` and every launch read a prepared entry again when its `generation.id` on disk no longer states the Generation the service admitted.
An entry replaced on disk is therefore listed and launched as the replacement, and an entry removed from disk answers `not_prepared`, without a restart.
An entry whose `generation.id` is present and cannot be read is listed and refused as `damaged` for that request, and the service keeps the Generation it admitted.

## Filesystem calls

Every `filesystem` route takes a JSON body with an absolute `path` and answers `200` with one document.
A cause the guest reported is in the document's `refusal`, one of `not_found`, `denied`, `wrong_kind`, `already_exists`, `not_empty`, `too_large`, `unsupported` and `failed`.
A refused operation did not happen, with three exceptions that take several steps in the guest and may have done some of them: a `filesystem/remove` with `recursive` true may have removed part of the tree, a `filesystem/write` without `atomic` may have created or partly written the file, and a `filesystem/mkdir` may have made some of the parents, or the directory without its `mode`.
A refusal is final for the same request: the guest was reached and declined.
`failed` is every cause the guest does not name, a full filesystem among them.
`filesystem/remove` with `recursive` true takes as long as the tree is large, up to one hour, and the sandbox serves nothing else meanwhile, as during a command.
A write, `filesystem/chmod` and `filesystem/rename` have the same hour, because the first change of a file that came with the image copies all of it.
A sandbox held by a machine host of an earlier build keeps the former limit of 10 seconds, for a write, a chmod and a rename too, until it is launched again.
One that takes longer than its limit ends the sandbox, which then reads `stopped` with the reason `machine_lost` ([ADR 0090](../../engineering/adr/0090-keep-alive-required-preparation-and-prewarm-revision.md)).
`filesystem/remove` leaves out a `/` or `/.` at the end of `path`, so `link/` removes the link and never what it names; before, a recursive remove of it emptied the directory the link named and answered `wrong_kind`.
A filesystem call waits at most 25 seconds behind another operation of its sandbox, most often a command, when its request states `soma-api-version` 1.19 or later.
It is then answered `429 turn_busy`, which is retryable: nothing was read or changed, and the same call may be sent again.
A request that states an earlier version, or none, waits for as long as the operation takes, as before.
On the public runner every `fs`, `files` and forwarded `filesystem` call has that bound: the first two are answered `429 SANDBOX_BUSY`, and a forwarded one `429 turn_busy`.
The bound there is on the first of the guest operations a call is made of; a call of which one was served goes on, and an upload is given up in the same way before each of its transfers.
A filesystem call that waits behind another operation of its sandbox when its caller closes the connection is given up and never carried out, so a save its caller gave up on does not land on a later one.
Closing only the sending side of the connection counts as closing it while the call waits.
On the public runner, cancelling the one request over HTTP/2 or HTTP/3 counts as closing the connection does.
A command is held to the same on the loopback listener and on the public runner: one that still waits behind another operation of its sandbox when its caller closes the connection never runs, so a caller may send it again without having it run twice.
Before, such a command ran once the operation before it had ended.
A call that was already sent to the sandbox when its caller left, and a command that has started, run to their end ([ADR 0118](../../engineering/adr/0118-waiting-requests-that-end-and-answers-that-say-what-happened.md), [ADR 0115](../../engineering/adr/0115-platform-only-host-routes-and-admission-refusals.md)).

Since 1.18 ([ADR 0087](../../engineering/adr/0087-paged-listings-directory-modes-and-atomic-replace.md)):

- `filesystem/list` accepts `offset`, the number of entries to skip.
  One listing carries at most 1024 entries, and fewer when names are long.
  A Generation whose guest agent is below API level 2 does not shorten it: there a directory of long names ends the sandbox, until the Generation is rebuilt ([ADR 0106](../../engineering/adr/0106-a-command-ends-when-its-group-lets-go-of-its-output.md)).
  When `more_entries` is true the document carries `next_offset`, and the caller sends it as `offset` to continue, until `more_entries` is false.
  The offset counts entries in the guest kernel's order, so a directory that changes between two listings can repeat an entry or miss one.
- `filesystem/mkdir` accepts `parents`, which defaults to true, and `mode`, an integer within `0o777`.
  With `parents` false a missing parent is refused `not_found` and an existing path `already_exists`.
  The mode is set on a directory the call created; a directory already there keeps its mode, and parents made on the way get the guest's default.
  A symbolic link to a directory counts as already there, so the directory it names keeps its mode and the link is never removed.
  With `parents` and a `mode`, a path that ends in `/.` names the directory before it, and an absent path that ends in `..` is refused `wrong_kind`; before, both could answer success without the mode.
- `filesystem/write` accepts `atomic`, which defaults to false.
  With `atomic` true the bytes fill a hidden sibling named `.soma-write-<random>` that is renamed over the target, so a reader sees the old file or the new one and a transfer that stops leaves the target as it was.
  The target must be a regular file or absent, and anything else is refused `wrong_kind`.
  The new file keeps the old one's permission bits, or gets `0o644`, and belongs to the guest agent's user.
- A `mode` on mkdir and an `atomic` write need a guest agent of API level 2, and an older one refuses them `unsupported`.

A request that states none of these fields is served exactly as before 1.18.

## Limits a caller can meet

A request whose head or body takes longer than 60 seconds in all to arrive receives `408 request_timeout`, and its connection is closed.
A restore and a resume from a suspension count toward the concurrent create limit, and receive the same `503 runtime_busy` with `Retry-After: 0`.
On the public runner a create, a fork and a restore hold their place in the runner's own create limit until the launch has ended, also when the create was answered early or its client went away, and one beyond the limit is answered `429 runtime_busy`.
A restore there of a sandbox the runner has no record of is answered `429 runtime_busy` as well while a restarted runner has not yet recovered its sandboxes, and so is every fork whose source it has no record of, and a fork that states an `operation_id` and whose new sandbox it has no record of ([ADR 0116](../../engineering/adr/0116-runner-project-scope-and-lifetime-ledger.md)).
Every other public runner call that names in its path a sandbox the runner has no record of is answered `429 runtime_busy` with `Retry-After: 0` during that time too, where it was answered `404` and a caller could take a sandbox that still ran for a destroyed one ([ADR 0112](../../engineering/adr/0112-runner-streams-journal-feed-and-intake-bounds.md)).
So is the removal of a checkpoint the runner cannot find then, unless the caller's key is not limited to projects and the request names the sandbox and the state digest: that one is served.
A removal that names the sandbox and leaves out the state digest is answered the same `429` then, and not `400 INVALID_PARAM`.
The list of sandboxes leaves out the ones still to be recovered.
Commands, filesystem calls and terminal calls wait for one turn at their sandbox.
A read of one sandbox, a pause, a resume, a checkpoint, an egress open or close and the dial of a tunnel take no turn, but each asks the sandbox's machine host, which answers one request at a time, so behind a running command each waits on a worker as those calls do and is counted with them.
So do `GET` and `PATCH .../resources` and `GET` and `PUT .../autosize`, which are counted the same way.
A volume attach, detach and destroy are counted at the sandbox their body names, and a volume read at the volume it names.
A tunnel is counted there only while its guest port is being dialled, not for as long as it stays open.
Open tunnels have limits of their own, by default 16 for one sandbox and 4096 for the service, and one tenant may hold three quarters of the service's across its sandboxes; the platform's own requests on the loopback listener are held to no such share.
One beyond any of the three is answered the retryable `429 tunnel_limit`, `TUNNEL_LIMIT` on the public runner.
Before, one tenant could hold them all ([ADR 0035](../../engineering/adr/0035-tenancy-metering-and-observability.md)).
The process that holds one sandbox relays at most 64 tunnels, whatever the configured limit, and refuses the next with the same answer; one tunnel can count there for up to ten seconds after the service closed it.
A tunnel honours half-close in both directions: a client that has closed its write side receives the rest of the guest's answer, and a guest that has ended its side receives what the client still sends.
Once either side has ended, 60 seconds in which no bytes move, or the idle limit when that is shorter, end the tunnel.
A client that has closed its write side and expects a slower answer keeps that side open instead.
A client that is gone looks the same as one that closed its write side, so its tunnel can count toward every limit for that long when the guest neither sends nor ends.
Before, a client that closed its write side lost the guest's answer, and the tunnel ended as soon as the guest ended its side.
A sandbox held by a machine host of an earlier build keeps that behaviour, and has no bound of 64, until it is launched again.
On the public runner traffic through a tunnel restarts the sandbox's idle timer each time bytes are passed on, in either direction; before, it counted only every 15 seconds, so a sandbox with a shorter idle timeout ended with its tunnel in use.
One sandbox may have an eighth of the service's workers in flight, or four when that is more, and never the whole pool unless it is one worker; beyond that it answers `429 sandbox_busy`.
One tenant may hold three quarters of the workers across its sandboxes, beyond which it receives `503 runtime_busy`.
A stop, a suspension and a destroy are counted apart from those, so each reaches a sandbox that has its share of them waiting.
Two stops or suspensions may wait at one sandbox, and two destroys beside them; one tenant may have a sixteenth of the workers, and at least one, waiting on stops and suspensions, and as much again on destroys.
Beyond those they answer `429 sandbox_busy` and `503 runtime_busy` as the other routes do.
The public runner leases from the same workers, so its commands, its `fs` and `files` calls, its read of one sandbox, its pause, resume and checkpoint, its egress open and close, the dial of its tunnels, and the `filesystem`, `terminal`, `resources` and `stop` calls it forwards are counted against the same shares, by the tenant of the key that made them.
A create on the runner with a `run` block is counted against its tenant's share too, for as long as its command runs, and beyond it is answered `429 TENANT_BUSY` before a sandbox is created.
A runner egress close that is refused for want of a place or a worker leaves the window it names due at once, so the runner's sweep closes it whether or not the caller asks again.
A runner destroy is counted among its tenant's destroys in the same way, so a tenant with a sixteenth of the workers, and at least one, already waiting on destroys receives `429 TENANT_BUSY` for the next, and the sandbox it named is left as it was.
The same admission can answer `429 SANDBOX_BUSY` when two destroys of that one sandbox already wait; the runner claims a sandbox for one destroy at a time before it asks, so that takes destroys of the same sandbox waiting on the loopback listener.
The destroy the runner's reaper sends for an expired sandbox is the runner's own and takes no tenant's place.
From the moment a destroy, a caller's or the reaper's, has claimed a runner sandbox, every command, held call, timeout extension and further destroy sent to that sandbox, a restore of it and a fork onto it are answered the retryable `409 SANDBOX_BUSY` with `retry_after_ms` 200 ([ADR 0116](../../engineering/adr/0116-runner-project-scope-and-lifetime-ledger.md)).
A held call is a read of one sandbox, a file call, a terminal call, a read or change of its resources, a pause, a resume, a stop, a checkpoint, an egress call or the dial of a tunnel.
A fork onto a sandbox is one sent again with the `operation_id` that made that sandbox; a fork from a claimed source is not refused for the claim.
Once the sandbox is gone, or its hard deadline has passed, the held calls and the extension are answered `404`.
So are the restore and the fork past the hard deadline, and for the ten minutes the runner remembers a sandbox that is gone; after that they are answered as for a sandbox it holds no record of.
Before, a claimed sandbox did not refuse a held call, an extension, a restore or a fork: each went on, and could be answered as served on a sandbox that was then destroyed.
A runner call beyond its sandbox's share is answered `429 SANDBOX_BUSY` and one beyond its tenant's share `429 TENANT_BUSY`, before any worker is taken; both are retryable and carry `retry_after_ms`.
A place on the runner is held until the call it was taken for has ended, whether or not its caller is still connected.
What a tenant's clients leave unread on one runner is counted in two shares of 128 MiB, and a call whose answer would count in a full one is answered the same `429 TENANT_BUSY`, before anything is done for it, until they have read or closed some.
One share is for what a sandbox produced: a command, a create with a `run` block, a listing of the tenant's sandboxes, a listing, a read and a download of files, and the forwarded `filesystem` and `terminal` calls.
The other is for answers that repeat what the caller sent: a fork, a restore, the forwarded `stop` and `resources` calls, and every other `fs` and `files` call.
Every other call is served, a create without a `run` block, an extension, a read of the sandbox's state, a destroy and an egress close among them, and its answer counts in the second share.
Before, a create with a `run` block, a fork, a restore, a stop, a resources call and every file call but a listing, a read and a download were served whatever the tenant had left unread.
`TENANT_BUSY` is therefore new on `POST /api/v1/sandboxes`, for a body with `run` only, and on `POST .../fork` and `POST .../restore`, and a client must handle it there.
It is the platform error envelope with `retry_after_ms` 1000 and no `Retry-After` header, and it says that nothing was started: no sandbox was created and none of the tenant's places is held.
The other `429`s of these routes are the short bodies `{"error":"runtime_busy"}`, with `Retry-After: 0`, and `{"error":"rate_limited"}`.
Such a refusal still starts the idle time of a sandbox on that runner again.
A refusal in the platform's error envelope carries at most 512 bytes of its message and 128 of each text in its details, followed by `...` where it was cut, and no refusal is longer than 4 KiB; before, it repeated a field name the caller sent at any length.
An `fs` or `files` call whose path is longer than 4,096 bytes as sent is answered `400 INVALID_PATH`, and an `fs/chmod` whose mode is longer than 256 bytes `400 INVALID_MODE`.
An `fs/write` whose mode is not three or four octal digits is answered `400 INVALID_BODY`.
A listing of a directory leaves out entries whose names are not UTF-8 and says how many in `omitted`, which is absent when there are none ([ADR 0056](../../engineering/adr/0056-runner-serves-the-platform-file-contract.md)).
A read of a whole file through `fs/read` that finds no room for its contents is answered so too.
An answer already made is not dropped for that, and a download goes on in smaller pieces ([ADR 0112](../../engineering/adr/0112-runner-streams-journal-feed-and-intake-bounds.md)).
A client must take the headers and then each 64 KiB of any runner answer, or what is left of it, within 240 seconds.
It must take a download, and an answer forwarded from another runner, at about 35 KiB/s: such an answer may wait for it for 120 seconds in all over each 4 MiB it takes.
The output of one `exec/stream` may wait for it for 120 seconds in all; output after that is dropped, and the stream ends with the `error` event `STREAM_OUTPUT_DROPPED` in place of `exit`, or with no closing event.
Past the first two limits the answer is cut short: the stream is reset on HTTP/2 and HTTP/3, and the connection is closed on HTTP/1.1.
A connection over TCP whose client takes nothing of what is being written to it for 300 seconds is closed.
Time spent waiting for a command that writes nothing does not count.
A JSON body of more than 16,384 values is refused by the public runner as a body that is not JSON.
A stop, a suspension or a destroy waits at most 30 seconds for another operation, most often a running command, to let go of its sandbox, and then receives `429 turn_busy`.
`turn_busy` on these three routes is sent to a request that states `soma-api-version` 1.18 or later; a request that states an earlier version, or none, receives `500 state_store_failure` with `retryable` true, which is what the same conflict answered before 1.18.
A stop so refused changed nothing, and a suspension so refused ended nothing but may leave the sandbox with less memory, as [Suspend a sandbox and resume it](#suspend-a-sandbox-and-resume-it) says; a destroy so refused has already closed the sandbox to new commands, or claimed the launch it waited behind, and the same destroy sent again finishes it.
A stop or a suspension that was still releasing the machine when a destroy gave up behind it is answered `500 state_store_failure`, and the destroy sent again records the end.
A destroy that gave up behind another destroy of the same sandbox leaves that one to finish, also when the sandbox keeps published checkpoints ([ADR 0105](../../engineering/adr/0105-bounded-termination-waits-and-launch-settlement.md)).
A destroy of a sandbox that keeps published checkpoints takes over a stop it gave up behind as every other destroy does; before, it left that stop to finish, and the sandbox ran on when the stop failed.
A destroy does not wait for a running command to end by itself: it asks the backend to release the machine under it.
The KVM host cannot do that while the command runs, because a machine there answers one caller at a time: such a destroy waits up to 120 seconds, fails with the sandbox as it was, and succeeds when sent again after the command has ended.
A stop, a suspension and a live volume detach wait until the guest has written what it holds, for at most five minutes; a guest that has not answered by then is ended ([ADR 0090](../../engineering/adr/0090-keep-alive-required-preparation-and-prewarm-revision.md)).
A caller that sets a timeout of its own on these routes gives them longer than that.
Before, a stop gave the guest 5 seconds to write it, a suspension 5 and a detach 10, and the sandbox was ended with the rest unwritten.
A `DELETE` does not wait for it, whether or not the sandbox keeps published checkpoints, so a caller that needs the last writes on a durable volume stops the sandbox first.
A stop resumes a paused sandbox so that its guest can write them, and its workload runs again until the guest has.
Before, a paused sandbox was stopped as it was and what its guest had not written was lost; one held by a machine host of an earlier build still is, so its caller resumes it before the stop.
A live attach or detach that found a virtual CPU or a disk of the host slow to stop is refused, and the sandbox keeps the workspace it had.
A connection beyond the service's connection limit receives `503 connection_limit`.
These refusals are all retryable.

The public runner runs the command line of `exec`, `exec/stream` and a create's `run` with the sandbox's own `/bin/sh`, exactly as it was sent ([ADR 0048](../../engineering/adr/0048-command-context-reaches-the-runner-and-the-facade.md)).
Before, a line of plain words ran without a shell, and a newline in it was taken for a space, so two commands on two lines ran as one.
A missing program is therefore a completed command with exit code 127, and one that cannot be executed is one with exit code 126.
Before, a line of plain words that began with an absolute program was answered `400 EXEC_SPAWN_FAILED` with `details.errno` for either.
That code now means that the sandbox has no usable `/bin/sh`, or that the `cwd` the request names could not be entered.
An image without `/bin/sh` runs no such command line.
An `env` name that is not a shell identifier, which is letters, digits and underscores without a digit first, may be dropped by the sandbox's shell without an error, where a line of plain words used to pass it on.
A line over 4096 bytes sent without `stdin` reaches the shell on standard input, where it is read with the sandbox's `cat`; an image without `cat` answers such a line with exit code 126.
A line over 4096 bytes sent with `stdin` is refused `422 GUEST_AGENT_OUTDATED` by a sandbox whose guest agent is below API level 3, and a line over 32768 bytes is refused as too large by every sandbox; before, a line of plain words was held to those bounds word by word.

The public runner refuses an HTTP/3 request whose body is not the one it declared (ADR 0103).
A body that ends inside a DATA frame, or whose length differs from the request's `Content-Length`, is not served: its stream is reset with `H3_REQUEST_INCOMPLETE` or `H3_MESSAGE_ERROR`, and a streamed upload is refused as interrupted.
A DATA frame with no payload carries no meaning and does not end a body.
Neither does a frame of an unknown type, and a request stream with more than 64 of the two in a row is reset with `H3_EXCESSIVE_LOAD`.
Any other HTTP/3 frame may have 16 KiB of payload: a request stream with a longer one before its headers, as its header block or inside a body the runner reads whole is reset with `H3_EXCESSIVE_LOAD`, and a connection whose control stream carries one is closed ([ADR 0112](../../engineering/adr/0112-runner-streams-journal-feed-and-intake-bounds.md)).
Inside a streamed upload such a frame ends the body, which is refused as interrupted, and in a request the runner answers from its headers alone it is not read.
Before, such a header block was answered `431`, as one that decodes to more than 16 KiB still is.
The headers of an HTTP/3 request must arrive within 30 seconds, or its stream is reset with `H3_REQUEST_INCOMPLETE`.
A connection on which 1,024 streams ended without a request takes no more requests: the client receives a GOAWAY, later streams are reset with `H3_REQUEST_REJECTED` and may be sent again on another connection, and requests the runner had begun to serve are still answered.
A file part that gives its name only as `filename*=utf-8''<percent-encoded>` is stored under that name; before, it was stored as `upload`.
One that also has a plain `filename` is stored under that one, and its `filename*` is not looked at.
A multipart upload of more than 128 parts is refused `400 INVALID_BODY` ([ADR 0056](../../engineering/adr/0056-runner-serves-the-platform-file-contract.md)).
An HTTP/3 client that sends a GOAWAY still receives the answers to the requests it made; it closes the connection when it has them, and the runner closes one that is still open 240 seconds after the last answer was written.
HTTP/1.1 and HTTP/2 requests are held to their `Content-Length` by the HTTP library.
An HTTP/2 body whose stream is reset, with `NO_ERROR` too, is not taken for a whole one, whether or not its length was declared: a streamed upload is then discarded and the file it names stays as it was.

## Terminal calls and stopped commands

A sandbox has one terminal session, and `GET /v1/version` states that and the other terminal limits in `terminal`: `sessions_per_sandbox`, `max_input_bytes`, `max_wait_ms`, `max_columns` and `max_rows`.
An open takes a size and nothing else, so a working directory, an environment and a program are typed, in writes of at most `max_input_bytes` each.

A sandbox serves one operation at a time, so a terminal call made while a command runs waits for the command.
Every terminal route accepts an optional `turn_wait_ms`, from 0 to 60000 ([ADR 0095](../../engineering/adr/0095-terminal-turn-wait-and-stopped-command-output.md)).
A call that could not start within it receives `429 turn_busy`, which is retryable: nothing was typed, read, resized, opened or closed, and the same call may be sent again.
A call without the field waits for as long as the operation ahead of it takes.

Terminal reads that wait for output may hold half of the service's workers between them.
A read beyond that is still answered as a read that waited, up to 100 milliseconds later than its output arrived.
The bound is one count over both listeners, because the public runner forwards its `terminal/read` to the same workers: a read relayed by the runner takes a place in it, and one beyond it is answered the same way.

A command may use the whole of the `timeout_ms` it was admitted with, up to 3600000, and its sandbox is kept ([ADR 0108](../../engineering/adr/0108-local-suspension-custody-sealed-checkpoints-and-the-docker-contract.md)).
Before, a KVM sandbox was released and its command answered as a lost machine when the command ran, or a streamed one was silent, for more than about five and a half minutes, and in some cases when it wrote close to 16 MiB of output.
A sandbox that a machine host of an earlier build holds outside a jail keeps the five minute limit until it is launched again.
A sandbox that a machine host of an earlier release holds, in a jail or not, and that was created without `keep_alive`, is lost after a command that ended more than 30 minutes after the request before it: the command is answered, and the next request finds no machine.
That lasts until the sandbox is launched again.
On the Docker and macOS development backends, a command whose container has stopped or is gone is answered `503 backend_unavailable`, where the exit status of the container client or, on macOS, `502 backend_failure` could be the answer before.
A command sent while its sandbox is being checkpointed starts when the checkpoint has ended, so a caller's own timeout covers more than `timeout_ms`.
A command whose sandbox served other requests for 17 minutes is given up without having been sent: nothing ran, the sandbox is kept, and the answer is `429 turn_busy`, which is retryable.
A filesystem call, a terminal call and a suspension are answered the same way for the same condition, and a suspension so refused leaves the sandbox running.
So is each of them when the service could not reach the sandbox's machine host for a reason of its own, such as having no file descriptor left: the request was not sent, and the sandbox is kept.
So is a suspension when the service needed 15 seconds or more to record that it begins.
Before, such a command or suspension was answered as one whose machine was unavailable, and the sandbox was released.
A suspension refused for this or any other reason, whose sandbox the service could then not record as running again because its state store could not be written, answers the retryable `500 state_store_failure` instead ([ADR 0105](../../engineering/adr/0105-bounded-termination-waits-and-launch-settlement.md)).
The sandbox then runs on but answers no command until the same suspension is sent again, or the sandbox is stopped or destroyed.
When a destroy, or a stop that ends commands, gave up waiting behind that suspension and has claimed the sandbox meanwhile, the refused suspension answers that conflict instead: `429 turn_busy` to a request that states `soma-api-version` 1.18 or later, and `500 state_store_failure` to every other one.
The sandbox is then recorded as ending and answers no command, and the same suspension sent again answers `409 state_conflict`, which is not retryable.
The destroy or stop that claimed it, sent again, ends it, and so does any other destroy.
A suspension whose sandbox was read and has ended, and whose end the state store then refused to record for about three seconds, answers `500 suspension_store_failed`: the sandbox and its memory are gone, and no repeat brings them back although it says `retryable` true.
Before, one failed write was enough, and it was answered `500 state_store_failure`, which did not say that the sandbox had ended.
`turn_busy` for this condition is sent to a request that states `soma-api-version` 1.18 or later; every other one receives `503 backend_unavailable`, as before, for a sandbox that is now kept.
The MCP server answers `busy`, which is retryable; before, it answered `conflict`, which is not.
The message says only that the machine could not take the request and that nothing was done, because the caller cannot tell the causes apart: a sandbox whose machine ended while the request waited is answered this way too, and the request sent again finds that it is gone.
The public runner answers `429 SANDBOX_BUSY`, which is retryable, without `details.sandbox_alive` for the same reason, and the `filesystem` and `terminal` calls it forwards state no API version and so receive the `503`.
A runner's `fs/write` with `append` that stops where part of its content may already be in the file, for this or any other cause, is answered `422 FS_OPERATION_FAILED` instead, and is not to be sent again before the file is read ([ADR 0056](../../engineering/adr/0056-runner-serves-the-platform-file-contract.md)).
Such an append writes from the size the file had when it began, so what another process adds to the file meanwhile can be overwritten.
Appends sent to one sandbox through the runner take turns, so they do not overwrite each other.
A runner's read of a file that is seen to have been replaced or rewritten meanwhile is answered `422 FS_OPERATION_FAILED` and may be sent again, and a download of one is cut short.
That holds for a ranged read and one of `tail_bytes` too, whose `size` is the one the file had just before the read.
It is seen only when more than about 60 KB were read and the first 60 KB or so of them differ on a second look, so a caller that needs one whole version of a file that is being replaced compares a checksum of its own.
A public HTTP/3 connection that carries nothing for 300 seconds is closed, so a long and silent command is streamed or sent over HTTP/2.
The longer time itself changed no code and no field, so it is the same whatever API version a request states.

`413 output_limit` and `504 guest_timeout` on `POST /v1/sandboxes/{instance}/commands` mean the command ran until the guest stopped it.
The `result` of either refusal is the report a completed command returns, with `execution` reading `output_limit_exceeded` or `timed_out` and `stdout` and `stderr` holding what the command had written.
The same operation id sent again is answered `409 replay_unavailable` and runs nothing, because the command may have done part of its work; before, it ran a second time.
Every other refusal of the route has a null `result`.
`400 workload_rejected` on that route means that the command was refused before a process started, by the host or by the guest, and that the sandbox was kept.
A `user` the guest does not have is the common cause, and sending the same command again does not help.
The public runner answers `400 WORKLOAD_REJECTED` with `details.sandbox_alive`, on `exec` and as the closing `error` event of `exec/stream`.
Before, a refusal by the guest was answered as a lost machine, `502 backend_failure` or `502 AGENT_UNAVAILABLE`, both retryable, and the sandbox was released.
`422 guest_agent_outdated` (`GUEST_AGENT_OUTDATED` from the runner) keeps the sandbox too, in a jail as well as outside one: the guest's agent cannot carry an argument over 4096 bytes and was sent nothing ([ADR 0051](../../engineering/adr/0051-guest-api-level-and-ranged-files.md)).
All of these codes existed before and are sent whatever API version a request states: a caller that knows none of the change reads a refusal it already handles, for a sandbox that is still there.
The answer rests on the guest's own word, so it is no proof against a hostile workload that nothing ran ([ADR 0090](../../engineering/adr/0090-keep-alive-required-preparation-and-prewarm-revision.md)).
`502 guest_interrupted` means the process that ran the command died and the sandbox was released, so it is not retryable; before, it said it was.
`POST /v1/sandboxes/{instance}/stop` answers the same code as retryable, because the identical stop sent again records the sandbox as stopped ([ADR 0114](../../engineering/adr/0114-mcp-backend-choice-and-a-stop-that-may-be-sent-again.md)).

`GET /v1/sandboxes/{instance}/autosize`, and a `PUT` of it with `enabled` false, answer from what the service stored and do not wait for the machine, so they work while a command runs.
A change of size that was already asked of the machine when sizing is turned off may still be made in the next seconds, and `history` then names it.
A `PUT` that sets a range answers `503 resize_unavailable`, which is retryable, for a sandbox that runs but could not be reached.
Both answer `404 machine_not_found` only for a sandbox this host does not hold.
A stopped sandbox the host still holds keeps its range for its next start, from which it is sized again within about half a minute: `GET` answers `200` with the kept range, `PUT` with `{"enabled":false}` answers `200` and removes it, and `PUT` with a range answers `409 sandbox_not_running`, because a range is checked against the running machine.
Before that change all three answered `404 machine_not_found` ([ADR 0111](../../engineering/adr/0111-loopback-suspension-tenancy-volume-release-and-resize-answers.md)).
`history` stays in the answer that turns sizing off and in every `GET` after it, until one hour after its newest change, or until a range is set again, the sandbox is destroyed or suspended, or the service restarts, so a caller can read the last changes even when that answer was lost; before, it was empty from then on.
A range for a sandbox whose size can never change while it runs receives `501 unsupported_backend`.
A sandbox with a range is read every two seconds and changed between its commands, not while one runs, so memory that one long command needs has to be there when it begins.
What a `PATCH .../resources` sets is not undone by a change decided from the size before it, unless that change was already on its way to the machine's host when the `PATCH` arrived ([ADR 0111](../../engineering/adr/0111-loopback-suspension-tenancy-volume-release-and-resize-answers.md)).
The limit and the total in `usage` are never from before the last change in `history`, and `usage` is `null` after a `PATCH .../resources` or a refused suspension until the sandbox has been read again.
A guest that has used nearly all its memory and is at work is given more, one step at a time, and no more once it leaves a step untouched.
A `max_memory_mb` that is not a whole number of 2 MiB blocks above what the sandbox started with is reached up to the last whole block.
Reading a sandbox's size or its range, and what automatic sizing itself reads and changes, does not count as use of the sandbox, whatever API version a request states: one that nobody uses ends after 30 minutes unless it was created with `keep_alive`.
Before, a range kept it alive, and it still does for a sandbox held by a machine host of an earlier build, until it is launched again.

`PATCH /v1/sandboxes/{instance}/resources` answers `409 resize_not_applied`, which is not retryable, when the change applied nothing; its `result` is the report a success carries, and states the reason for each dimension.
A change that states an `operation_id` is answered once: the same identity with the same request replays the first answer without touching the machine, and the same identity with another request receives `409 state_conflict`.
Only the latest answered attempt of a sandbox is remembered, and only by the running service.
While one such change is being applied, another that states an `operation_id` receives `429 sandbox_busy`, which is retryable: send it again with the same identity.

## Publish a prepared Generation

The platform tenant can call `POST /v1/prepared/generations` to verify and atomically install a prepared Generation into `SOMA_GENERATION_STORE`, or to compile and certify one locally from an OCI image layout or custom rootfs tar archive.
Any non-platform caller receives `403 platform_only`.
Each request names a validated `reference` and exactly one source (`bundle_path`, `bundle_archive_path`, `bundle_archive_base64`, `oci_layout_path`, or `rootfs_tar_path`).
Every staged entry is checked for symbolic links, independently re-verified through full `verify_generation` and `admit_installed_generation` checks, synchronized to disk, and atomically committed from `.incoming` under an exclusive lock.
A newly installed entry answers `201` with its `PreparedSummary`, an identical repeat answers `200`, and a conflicting `generation_id` for an already-claimed reference fails closed with `409 reference_conflict`.

A compile request (`oci_layout_path` or `rootfs_tar_path`) runs inside the request and can take minutes, so a caller needs a timeout longer than the compile or repeats the request (ADR 0094).
A compile request with `disk_mib` 0 is refused with `422 invalid_source` before anything is built, because the machine is certified by a snapshot and a snapshot needs a writable disk.
`rootfs_tar_sha256` states the SHA-256 of the archive file's bytes as `sha256:` and 64 lowercase hexadecimal digits, and is accepted only with `rootfs_tar_path`.
An archive with another digest is refused with `422 verification_failed` before anything is built.
A digest pin in `reference` must equal the digest of the OCI manifest the Generation is certified from, which for a rootfs archive is a manifest SOMA generates and not the digest of the archive.
A wrong pin is refused with `422 verification_failed`, and for a compile the `reason` names the digest that would be accepted.
A caller that knows only the archive digest publishes under a tag and states the digest in `rootfs_tar_sha256`.
`PreparedSummary` carries `oci_manifest_digest`, the digest a pinned reference to the entry would carry, on this route and on `GET /v1/prepared`.

A compile request whose reference already resolves is answered `200` with the installed `PreparedSummary`, and nothing is compiled, when the caller asks for the installed entry, the entry has the requested shape, and the entry was certified from the source the request names.
A caller asks for the installed entry by pinning the reference to a digest, by naming the `generation_id` the entry has, or by setting `reuse_existing` to `true`.
`reuse_existing` defaults to `false` and is accepted only with a compile source.
The shape is the vCPUs, boot memory, memory ceiling, disk, lifetime and compiler policy, with the default of each absent field.
The source is read on every such repeat and nothing about it is taken on trust.
The service derives the digest of the OCI manifest a compile of the source would be certified from, which for a rootfs archive costs one pass over the archive, and compares it with the `oci_manifest_digest` the entry records.
An archive that is not the one `rootfs_tar_sha256` states is refused with `422 verification_failed` on a repeat as on a first compile.
A source that is another one than the entry was compiled from, or that can no longer be read, is not answered from the entry: the request goes on to the compile and ends as a first compile of that source would.
A tag reused for a rebuilt root filesystem therefore ends in `409 reference_conflict` with `existing_generation_id` in the result, and never in `200` with the older Generation.
A compile that finds the reference claimed when it commits is answered under the same conditions.
Every other repeat is compiled, and a different Generation for a claimed reference is `409 reference_conflict`.

`rootfs_tar_sha256` and `reuse_existing` are read from 1.18.
The request body refuses unknown fields, so a service before 1.18 answers a request that carries either with `400 invalid_input`, as it answers any body it cannot read, on every publish.
A caller that sends either names `1.18` in `soma-api-version`, so an older service answers `400 api_version_unsupported` instead, or reads `GET /v1/version` first and leaves the fields out for a service below 1.18.
`oci_manifest_digest` in `PreparedSummary` is absent before 1.18, and a caller that needs it treats an absent field as unknown.

Every directory in `SOMA_GENERATION_STORE` whose name starts with `.incoming` is staging and is never read as an entry.

## Portable extra data volumes (1.20)

From 1.20, a Generation prepared with `SOMA_PREPARE_EXTRA_VOLUMES=N` (`1..=4`) declares up to four dynamic virtio-blk extra data-volume slots (`/dev/vdd` through `/dev/vdg`), mounted at fixed host-controlled paths (`/mnt/volumes/0` through `/mnt/volumes/3`).
`GET /v1/prepared` reports `extra_volume_slots` (`0..=4`) on every resolved entry.
Portable data volumes (`kind: "data"`) are scoped to their owning tenant and carry no Generation lock, so a detached data volume can be moved across sandboxes and templates within the same tenant while cross-tenant access is refused with `403 wrong_tenant`.

- `POST /v1/volumes/attach` accepts optional `kind` (`"workspace"` default or `"data"`), `slot` (`0..=3`, required for `"data"`), `read_only` (default `false`), and `size_bytes` (4 KiB-aligned between 4 MiB and 1 TiB on first create; `0` or omitted preserves an existing volume's size).
- `POST /v1/volumes/detach` accepts optional `kind` and `slot` (`0..=3`). If the guest holds open files on `/mnt/volumes/<slot>`, detach returns `409 volume_busy` and leaves hostd state `attached`. Detaching a volume on a stopped or absent sandbox releases hostd state directly.
- `POST /v1/volumes/destroy` with `kind: "data"` and `DELETE /v1/volumes/{volume}` (with an empty body or optional JSON body) destroy a detached portable data volume without requiring any sandbox to be stopped.
- `POST /v1/sandboxes` accepts optional `extra_volumes` (array of up to 4 `{ volume_id, slot, size_bytes, read_only }` entries) attached after the sandbox reaches ready. If any attach fails, already-attached extra volumes are detached and the newly launched sandbox is destroyed before returning the error.
- Stopping or destroying a sandbox releases every attached portable data volume back to `detached` without deleting its backing file.
- Capturing a checkpoint while any extra data volume is attached is refused with `409 extra_volumes_attached`; detach all extra data volumes first.
