# Decisions waiting for an owner

This list holds decisions that a round of defect fixes raised and deliberately did not make.
Each needs an owner to choose, and then an ADR before the code changes.
Remove an entry when its ADR is written.

The ADRs from the same rounds, 0081 to 0117, and the amendment to ADR 0031 are proposed and also wait for approval.
Older ADRs gained sentences in the same rounds: 0020, 0021, 0034, 0038, 0042, 0058, 0077 and 0079, which are accepted, and 0048, 0049, 0051, 0052, 0053, 0054, 0055 and 0056, which are proposed.
None of them was run on KVM.

## Defects left open because the fix needs a decision

### Scope what a tenant reads of the host's prewarm set

`GET /v1/prewarm` answers every identified caller with the same host-wide document.
It names every image the host keeps warm, with its Generation, memory and claim counts, and under `uncovered_demand` the images launched on the host that no target covered.
Those counts come from every tenant's launches, so one tenant reads what others run and how often.
[ADR 0115](0115-platform-only-host-routes-and-admission-refusals.md) made the write platform-only and left the read open.
Decide whether the read becomes platform-only, which narrows the route for callers that read it today, or answers a tenant with a document reduced to what that tenant may know.

### Tell a running command from an abandoned one

An inspection answers Ready for a record left executing by a process that died, for as long as its machine is up.
The next command, stop or destroy recovers the record.
Telling the two apart needs `StateStore` to offer a turn that can be tried without waiting, which is a public interface change.
The limitation is stated in `crates/soma/src/engine/managed_inspection/executing.rs`.
[ADR 0095](0095-terminal-turn-wait-and-stopped-command-output.md) proposes `StateStore::turn_within`, which is that turn, and uses it for terminal calls only.
Using it in an inspection is still undecided.

### Keep copies of one checkpoint from drawing the same random values

Until the guest agent has refreshed the kernel's random generator, the processes of two forks or restores of one checkpoint can draw the same values ([ADR 0058](0058-resident-checkpoints.md)).
Decide between two ways to close it.
A VM generation identifier device lets the guest kernel refresh itself on restore, and needs ACPI in a guest kernel built without it, a new device in the machine contract, and new Generations; its driver also runs on an interrupt, so a short time remains.
Freezing the customer's processes before every capture, and thawing them after the refresh, leaves no such time, and needs a new guest request and a pause the running source notices at each checkpoint.

### Flush the guest's files before a checkpoint

A checkpoint does not ask the guest to write out its files, so a recovery that uses only the disk of a checkpoint can miss recent changes ([ADR 0067](0067-import-detached-workspaces-for-cold-recovery.md)).
Asking for it needs a new guest request and a new guest API level, and each checkpoint then waits for the flush, which can take minutes on a large sandbox with a slow disk.
The receipt needs a field that says whether the flush worked, and a build that reads receipts today refuses one with a field it does not know.
Decide whether every checkpoint flushes, only one that asks for it, or none.

### Say in the answer of a suspend that writes were lost

When the host's disk refuses the last writes of a guest that is being suspended, the sandbox is still answered as suspended, and only the host's log says so.
A guest that acknowledged Suspend cannot be given back, so refusing at that point would destroy the sandbox.
Decide whether the answer gains a field that says it, which changes a public interface.

### Narrow the system call filter before the guest runs

A jailed worker narrows its filter only when the broker sends `Seal`, which is after the machine has reported Ready, so the guest first runs under the wide startup filter.
Decide whether the worker should seal itself before the first `KVM_RUN` and keep `Seal` as an acknowledgement.
It was not attempted because only a KVM host can show that the narrow filter admits every call from restore to Ready, and a missed call would end every jailed launch.

### Capture a snapshot inside the jail

`capture_snapshot` boots the source machine of a Generation in its own process, without namespaces, a cgroup leaf or a system call filter, also on a host that jails every sandbox.
The guest it boots is the content of the image, so an image that attacks its host meets one barrier less there than a launch gives it.
A publish that compiles on the host starts the tool with an empty environment, which keeps the service's credentials from it and is no jail.
Capturing in the jailed worker needs a new worker request, descriptors for the objects a capture writes, and the system calls it makes in the filter, which changes the process topology.
Decide it before anybody but the operator chooses the content of an image that is captured.

### Require the head directory on the encrypted data mount

Checkpoints and durable volumes are refused anywhere but on the encrypted data mount.
The writable heads and the scratch disks of running sandboxes are not: they are files under `SOMA_HEAD_DIR`, wherever that is, and a fork or a restore copies the saved ones back to it.
[ADR 0053](0053-durable-data-volume.md) asks for encryption of the durable volume only.
Decide whether a host that declares an encrypted data mount must have its head directory there.
Refusing would stop every launch or fork on a host set up otherwise, so such hosts have to be moved first.

### Keep a guest kernel's branch tracking and disabled TSX across a restore

A snapshot does not carry `IA32_S_CET`, so on a host whose KVM offers indirect branch tracking a restored guest kernel runs without it ([ADR 0082](0082-restore-installs-the-host-cpu-template.md)).
Capturing the register makes the builds that check the allowlist without listing it, those from commit `180503a` on, refuse a snapshot taken on such a host.
Builds before that commit have no check and install the register if the host's KVM accepts it.
Masking the feature in the CPU template changes the template digest there, which older builds refuse as well.
Decide which of the two, and in which release, so that a build that accepts such snapshots is on every host before one writes them.
Branch tracking matters only on hosts with Linux 6.18 or later, which the review of the KVM sources named and nothing here has run on.

`IA32_TSX_CTRL` is lost in the same way, on a host that itself runs with TSX on: the pinned kernels turn TSX off at boot, and a restored guest has it on again.
Capturing it has the same effect on the same builds.
Decide it together with the first, and whether to audit the allowlist against every register the pinned kernels write.

### Name a full filesystem to the caller

The guest agent reports `ENOSPC`, `EDQUOT` and `EIO` as `failed`, the cause it uses for everything it does not name, so a caller cannot tell a full disk from any other failure.
A new failure code is a word an older host does not know, and a host that meets one ends the session, so the guest may send it only to a host that has said it reads it.
That needs a new guest API level and a request that carries the host's side of it, both in the authenticated guest protocol and in the agent built into every Generation.
Decide the code, how a host asks for it, and whether the runner's file routes then answer `507`.
Until then `failed` is final and not retryable for the same request, and [ADR 0087](0087-paged-listings-directory-modes-and-atomic-replace.md) says so.

### Compile Generations with a network, a volume or a warm plan over HTTP

The compile path of the prepared Generation API builds isolated Generations only: its shape has no network, persistence, volume class or capture-time warm plan.
Decide the new request and summary fields, their defaults, how they select a compiler policy, and who may declare a warm plan, which runs commands at capture time.

### Say what a destroy did when a checkpoint is kept

Destroying a sandbox that has a published checkpoint stops it and keeps the checkpoint, and still answers the state `destroyed`.
[ADR 0093](0093-recorded-launch-shape-and-honest-checkpoint-lifecycle.md) proposes the compatible half: the answer lists `retained_checkpoints`, and a request may set `discard_checkpoints`.
Decide whether the state word itself should change when something is kept, which callers that require `destroyed` would have to follow.
Decide also whether a kept checkpoint should expire, because nothing removes one that no caller discards.

### Reset a sandbox in one request

A reset is two requests today: stop then restore for a checkpoint, and destroy then create for the base Generation.
Decide whether a single reset route is wanted.
It needs an admission path that relaunches over a stopped record without a checkpoint, and a KVM run that shows the stopped machine's overlay is released.

### Upload a prepared Generation from another machine

An inline bundle archive is limited by the general request body limit, which is sized for a 4 MiB file, so a bundle with a root filesystem and a memory snapshot does not fit.
Decide whether to add a platform-only streamed upload followed by a commit, as checkpoint import has, and document the limit of the inline field.

### Fetch a prepared Generation's source from a URL

`POST /v1/prepared/generations` reads its source from a path on the host or from an inline archive, so a control plane must first place the artifact on every host.
A source named by URL and pinned to a digest would remove that step.
It would also make the host fetch from an address a request names, which is a new trust assumption: which hosts and schemes are allowed, what the fetch may reach on the host's own network, and what bounds its size and time.
Decide this together with the streamed upload above, because either one answers the same need.

### Apply the path policy to forwarded filesystem routes

The runner forwards `filesystem/{op}` with any absolute path, while its `fs/` and `files/` routes refuse paths outside the platform's policy.
No isolation boundary is crossed, because a command can read the same paths.
Decide whether to apply the policy to the forwarded routes, which narrows what they accept, or to drop them.

### Take the peer table from the control-plane feed

The runner ignores the feed's `runners` event and uses the peers in its own configuration, so a new or moved peer needs a configuration change and a restart.
Consuming the event would let the control plane choose where client bearer tokens are forwarded, which is a change of trust, and the event carries no server name to verify.
Decide between peers from the feed and documented static peers.

### State the processor topology leaves from the machine

CPUID leaves `0xB` and `0x1F` keep the host's thread and core shifts on a machine with several processors, so the guest can group processors that are not siblings.
Correcting them changes the CPU template digest and would refuse every snapshot already captured.
Decide between a new contract version and accepting the older digest, as the bridge in ADR 0082 does.

### Enforce sandbox visibility on the runner

The platform lets a sandbox be private to its creator and the organization's administrators.
The runner does not know a sandbox's visibility or a user's organization role, and the feed's `user_id` is not read, so any key of the tenant that reaches a sandbox's project can use a private sandbox through a runner.
Decide between feeding visibility and roles to the runner, and keeping keys or sandboxes that depend on visibility away from it.

### Require stated scopes by default

[ADR 0089](0089-runner-key-scopes.md) leaves `require_key_scopes` off, so a key whose feed record states no scopes may use every route.
Decide when the default becomes on, which needs every control plane in service to send `scopes`.

### Keep the CPU tier across a restore, a fork and a resume

A sandbox created with `cpu_tier` `dedicated` or `eco` is launched at the shared tier when it is restored from a checkpoint, forked, or resumed from a suspension, because those request bodies carry no tier and the durable record does not hold one.
Decide whether the tier belongs in the durable record, which changes its encoding, or in those request bodies, which leaves it to the caller to repeat.
[ADR 0080](0080-eco-cpu-tier-cgroup-weight.md) adds `eco` and leaves this as it was for `dedicated`.
`keep_alive` has the same gap, and [ADR 0102](0102-required-preparation-refusals-and-keep-alive-on-relaunch.md) closes it in the request bodies only: a restore, a fork and a resume accept the field and a caller must repeat it.
Decide the two together, because a record that holds one launch option can hold the other.

### Enforce a destination allowlist on the host

The broker admits three egress classes: denied, public internet and unrestricted.
A control plane that wants a sandbox to reach only named destinations has nothing on the host to ask for, so it writes the rules inside the guest, where a root process in the guest can remove them.
Decide whether `NetworkIntent` and the create request gain a bounded list of destination, protocol and port rules, rendered in the bundle's forward chain.
That changes the intent encoding and its digest, the broker protocol and the ruleset, and whether a sandbox keeps a rule set across a checkpoint.
It was not attempted because only a host with nftables and a broker can show that the rendered chain admits what it lists and drops the rest.
Until then a caller can state on the host only the three classes, and the egress window of [ADR 0096](0096-egress-windows-on-the-loopback-listener.md).

### Close an egress window when the service that opened it is gone

`soma-api` closes a window when it runs out, and closes every window when it starts, before it serves a request.
While the service is down nothing closes one at its own `ttl_ms`, because the broker holds no timer.
The machine host closes it fifteen minutes after its open, the longest `ttl_ms` a caller may state, because an open does not tell the host how long its window is.
Decide whether a window's own deadline belongs in the open the host receives, or in the broker, which would add a field to its `SetEgress` request and a timer to the daemon.

### End a running command on a hosted machine

A machine host answers one caller at a time, and a running command is one caller for as long as it runs.
A destroy asks the host to release the machine under the command, and that request waits behind the command.
The caller gives up after 120 seconds, the destroy is answered as a failure with the sandbox as it was, and the same destroy succeeds once the command has ended.
So on the KVM host a destroy does not end a command that is running.
The limitation is stated in `crates/soma/src/engine/managed_termination/claim.rs` and at `cleanup` in `crates/soma-local/src/backend/kvm/host/mod.rs`.
Ending the command needs a second way into the host, such as a release it accepts beside the request it is serving, or a kill of the host from outside followed by the release an absent host already gets.
Either changes the machine host protocol and what a cleanup may claim as evidence, and only a KVM host can show that the machine, its head and its network are released by it.
It was read from the code and not observed on a host: whether the release left waiting is served when the command ends, after its caller has gone, is not known and needs checking there.

### Serve a terminal while a command runs

A terminal call made while a command runs waits for the command, or with `turn_wait_ms` is answered `429 turn_busy`, because the guest agent serves one operation at a time.
A user therefore sees a terminal that does not echo for as long as a command runs on the same sandbox.
Decide whether the guest agent should answer terminal operations while it runs a command.
It changes the guest protocol and the engine's one turn for each Instance, and only a KVM host can show it is safe.

### Give a sandbox more than one terminal, and an open that starts a program

A sandbox has one terminal session, and an open takes only a size.
The MIOSA control plane wants one session for each browser tab, and wants to state a program, a working directory and an environment instead of typing them into a shell, where they are echoed and limited to 4096 bytes a write.
Both are new guest protocol, and neither was built in the round that proposed [ADR 0095](0095-terminal-turn-wait-and-stopped-command-output.md).
Decide whether to build them, and how a session is named on the wire.

### Keep the open terminal across a suspension

A suspension keeps the sandbox's processes except the shell of its open terminal and the program in the foreground there, a development server for example ([ADR 0034](0034-per-sandbox-state-and-suspension.md)).
The guest agent drops the terminal once it has acknowledged the suspension, and nothing tells the caller that a program ended with it.
Decide whether a suspension should keep the terminal.
Keeping it means that `terminal/open` after a resume answers `already_open` where it opens a new terminal today, and that whoever resumes the sandbox can read the output from before the suspension.
Ending it, as today, loses the program a user most likely suspended the sandbox to keep.

### Add a resizable machine contract above 16 GiB

A Generation with the memory device is machine contract version 3, whose ceiling of boot memory plus the hotplug region is 16 GiB, and whose vCPU limit is 8.
The fixed-memory contracts 5 to 7 reach 32 GiB and 16 vCPUs and have no memory device, so no instance can start small and grow to the largest size (SOMA issue 270).
This needs a new machine contract with the memory device and a 32 GiB ceiling, and the compiler profiles that select it, with and without the durable volume.
The placement code already admits it: `memory_layout::HotplugRegion` places a region of up to 64 GiB above the RAM.
What only a KVM host can show is that the guest kernel of that contract onlines blocks in a region that starts above 4 GiB and spans up to 28 GiB, that an unplugged region costs nothing in dirty tracking and in a snapshot, and that a grow to the ceiling, a checkpoint and a resume all hold.
MySQL 8 is one reason to carry the cache geometry: it crashes while it starts on contracts below 6, which report cache lines of 1 byte, and starts on contract 7.
Decide the contract's vCPU limit, whether it also carries the cache geometry and network offloads of contracts 6 and 7, and whether a grow is admitted against host memory, which nothing does for a start today.

### Build a guest kernel for more than 8 vCPUs

Compiler policies 5 to 9 admit up to 16 vCPUs, and every kernel configuration in `kernel/` sets `CONFIG_NR_CPUS=8`.
A Generation of up to 8 vCPUs compiles with those kernels, and one of 9 to 16 is refused as unsupported until its kernel is built for as many.
Decide which kernel a wide Generation uses.
Raising the limit in `soma-large.fragment` alone leaves the version 1 kernel and its digest as they are, and raising it in `soma-v1.fragment` changes the digest of every kernel.
Either needs a boot of 16 vCPUs on a KVM host first.
If production already uses a kernel built elsewhere for this, say which one, and commit its configuration here.

### Take a volume's size from the instance

A volume's class of 10, 20 or 40 GiB is written into the Generation's manifest and into the block device state its snapshot captured, and a launch whose volume is another size is refused (SOMA issue 263).
An instance that picks its own size needs the restore to set the device's capacity from the attached file instead of from the captured state, the guest to be told of the change and to grow its filesystem before it is ready, and the pool, the jail file size limit and the volume receipts to stop keying on the Generation's class.
That changes what a snapshot binds, so it is a snapshot compatibility rule, and only a KVM host can show that a restored guest sees the new capacity and grows into it.
Decide whether the class leaves the Generation identity, and whether a volume may also shrink.

### Give an instance room to grow that its Generation did not capture

A live resize is bounded by the vCPUs the Generation booted and by its boot memory plus the region its memory device declared, both fixed in the snapshot (SOMA issue 264).
A Generation built with more vCPUs and a memory ceiling gives every instance that room, and a launch that asks for fewer vCPUs is held to them by its CPU quota, so the platform's sizes can share one Generation up to 8 vCPUs and 16 GiB.
Room chosen per instance, rather than per Generation, would need vCPU hotplug or a restore that changes the region the guest was captured with.
Decide whether that is wanted once the contract above exists, or whether one Generation built at the plan's cap is the answer.

### Reclaim a pool worker whose machine is gone

A launch registered with `soma-hostd` holds a pool worker until something destroys the Instance.
A machine process that dies without doing so, or a failed launch whose withdrawal is refused, leaves the worker held, and a restart of the daemon within the same boot keeps it held too ([ADR 0109](0109-hostd-launch-starts-its-worker-and-one-daemon-serves-a-socket-path.md)), because the in-process launcher cannot tell whether the machine still runs.
Decide what evidence the daemon may act on.
[ADR 0098](0098-volume-destroy-names-its-instance-and-launch-ownership-switch.md) sketches the peer process of the launching connection, held as a pidfd and recorded in the ledger, which changes the record and the Host's trust and needs a KVM host to show.

### Make a configured socket mean volumes only

`SOMA_HOSTD_LAUNCH_OWNERSHIP=off` in ADR 0098 lets a host take the daemon's volumes without registering its launches.
Decide whether that should be the default, which changes what a host that registers today does on upgrade.
SOMA#216 stays open until then: a host with the socket alone behaves as before, and its deployment drop-in must add the variable.
The KVM-gated create with the socket set and the switch off, which SOMA#217 names as missing, is not written.

### Limit the disk speed of a machine

A jailed machine has no `io.max`, so one guest can take the whole disk speed of its host and slow every other sandbox there.
The jail can write the limit and reads it back, but no launch sets one (`cgroup_limits` in `crates/soma-local/src/backend/kvm/jailed/build.rs`).
Decide the bytes and operations per second for each machine shape or tier, whether an idle disk may be used beyond them, and where an operator sets them.
Two facts limit the choice.
The jail refuses a limit when the `io` controller is not delegated to its cgroup root, so every host has to delegate it before a build that sets one, or its launches fail.
The limit names one block device, while the head directory and the volume root can be on different ones, so the jail has to take a limit for each.
Whether buffered writes of a guest are charged to its own cgroup depends on the filesystem of the host, and needs a run on a KVM host.

### State the CPU weight a machine was given

`result.cpu_tier` on a create states the tier the launch was admitted with.
The weight is not written where a machine has no cgroup leaf, where a cgroup root is not configured for a machine that is not jailed, or where the kernel has no `cpu.weight`, and the answer still names the tier.
Stating what was applied needs a fact carried from the machine host back through the launch outcome, which changes the launch message and the backend interface and needs a KVM host to show.
Decide that, and whether a launch that names `eco` or `dedicated` should fail when the weight cannot be written.
Decide also whether `dedicated` should join the launch fingerprint as `eco` does in [ADR 0101](0101-eco-tier-is-part-of-the-launch-request.md), which needs a rule for dedicated workspaces recorded before it, and whether a workspace may change tier when it starts again.

## Follow-ups to decisions already proposed

- Whether to retire the legacy CPU template digest that [ADR 0082](0082-restore-installs-the-host-cpu-template.md) still admits.
- Whether to add an out-of-band count of dropped console bytes to `SerialCounters`, so a reader of the console in [ADR 0081](0081-bounded-serving-console.md) does not depend on a marker a guest can print.
- Whether the CLI and the MCP server should also tell an unfinished operation from a settled conflict, as `soma-api` does in [ADR 0091](0091-unfinished-operations-answer-operation-in-progress.md), which needs a way to tell an abandoned record from a live one first.
- Whether reconciliation should report a missing publication table, which needs a new drift code in the protocol of [ADR 0083](0083-network-ledger-retention-and-port-records.md).

## Upgrade and rollback

Several fixes of these rounds made a lock, a mark or a durable record the evidence that an earlier process is gone.
A build from before them takes none of these, so a process of one build can misread what a process of the other is doing.
Each hazard is recorded in the ADR that owns the rule; this section collects them.
None was exercised with two builds, and nothing here was run on KVM.

The one rule that covers all of them: before a process of a new build is started on a state root, a store, a cgroup root or a socket path, stop every process of the older build that uses it and wait for its requests to end, and do the same in the other direction for a rollback.

| Shared state | What goes wrong with both builds running | Recorded in |
| --- | --- | --- |
| Instance records under a state root | A build from before terminations took the Instance turn ends an Instance without holding it, and a new process that wins the turn concludes the other died and runs the same cleanup beside it. A build from before a launch took the turn launches without holding it. A launching record that a termination claimed carries `ending`, and a failed launch sent again over an unsettled attempt, or whose machine was released instead of published, carries `relaunched`; an older build refuses either record as corrupt, so it can neither inspect, launch over nor destroy that Instance. The same holds for the record of a suspension whose release did not complete, which an older build does not write, and for the record of an Instance destroyed with its checkpoints kept, which may say `stopped` with the cleanup method `forced`; destroy such an Instance with its checkpoints discarded before a rollback. | [ADR 0105](0105-bounded-termination-waits-and-launch-settlement.md) |
| Records of paused sandboxes that are kept beside the checkpoints | An older build refuses such a record as corrupt, so it cannot resume, start or destroy the sandbox. Start this build once with `SOMA_KEEP_PAUSED_RECORDS=0` before a rollback, which hands the records back. | [ADR 0120](0120-paused-sandboxes-outlive-a-reboot-and-capture-runs-in-the-jail.md) |
| Suspensions under a state root | An older process takes no claim, writes no mark and holds no lock on its plaintext, so a new process can resume the same Suspension, and its sweep removes plaintext the older process is using. An unreleased build of this branch reads `ran` only on the line after the mark, so a claim file of mark, `unsure`, `ran` reads there as not run. A resume an older build recorded names no Suspension: sent again here it is refused and its Suspension stays busy until it is discarded or expires. A resume this build recorded is launched a second time by an older build when its machine is gone. An older build seals under random identities, so this build does not recognise the repeat of a suspension an older one took. An older build knows only the host key in the store, so after a rollback a Suspension this build sealed is kept and cannot be resumed until this build is back; resume or discard it before. | [ADR 0108](0108-local-suspension-custody-sealed-checkpoints-and-the-docker-contract.md), [ADR 0105](0105-bounded-termination-waits-and-launch-settlement.md), [ADR 0034](0034-per-sandbox-state-and-suspension.md) |
| Machine host socket names in the host directory | The directory lock excludes only processes of the new build. An older process unlinks a name it could not connect to, and an older machine host unlinks its Instance's name by path when it leaves, so it can take the name of a new host. The displaced host notices within about fifteen seconds, stops serving, kills its jailed worker even while it runs a command, and releases its machine; until then two hosts can hold a machine for one Instance. A host whose machine is not in a jail first finishes the request it is serving, which for a command is its own timeout, up to an hour, and thirty seconds more, and at most five minutes on a host of an earlier build. A caller that stays connected and stops reading its answer can hold a host of this build for two and a half minutes more, and an older one without a limit, before it releases the machine. | [ADR 0108](0108-local-suspension-custody-sealed-checkpoints-and-the-docker-contract.md) |
| The binary of a running `soma-api`, replaced by an upgrade | A service starts machine hosts from the image it runs, so a launch message does not cross builds. An older service started them by its path, and once a new file has been renamed over that path, every create that finds no prepared host fails until the service restarts. Restart an older service as soon as its binary is replaced. | [ADR 0042](0042-machine-host-child-reaping.md) |
| Machine hosts and workers of an older build that hold a kept or paused machine | Such a worker sends its guest nothing of its own. When 24 hours pass without a guest request the agent resets the machine, and the older host boots one started by a create again on an empty root disk, so its processes and root disk are lost and it reads as running; one that was restored, forked or resumed reads as lost. A recursive remove longer than 10 seconds ends such a sandbox too. Launch these sandboxes again after the upgrade, and until then send each one guest request a day, such as a command; one that is paused cannot be sent any. | [ADR 0090](0090-keep-alive-required-preparation-and-prewarm-revision.md) |
| Machine hosts of an earlier release that run a long command | Such a host, in a jail or not, ends a machine launched without `keep_alive` when a command ends more than 30 minutes after the request before it. The command is answered and the sandbox is gone at the next request. A client of the new build cannot prevent it, and it lasts until the Instance is launched again. A host whose machine is not in a jail ends every command after five minutes and releases the machine. | [ADR 0108](0108-local-suspension-custody-sealed-checkpoints-and-the-docker-contract.md) |
| Machine hosts of an older build whose jailed worker dies | A host tells its own loop of a dead worker with a message only this build knows, and an older host refuses the line. A host from before API 1.15 stops watching its worker at once and stays after a crash until it is idle or destroyed. One at API 1.15 or 1.16 ends itself. A host of an unreleased build of this branch does not end one asked to stay. | [ADR 0090](0090-keep-alive-required-preparation-and-prewarm-revision.md) |
| Launch records under a state root that name `eco` or `keep_alive` | A build at API 1.15 or 1.16 records neither in the launch fingerprint. After the upgrade an exact repeat of such a create is refused once, and a stopped workspace created as `eco` starts only when the start names no tier. After a rollback the older build refuses to start a workspace this build launched with either. | [ADR 0101](0101-eco-tier-is-part-of-the-launch-request.md), [ADR 0102](0102-required-preparation-refusals-and-keep-alive-on-relaunch.md) |
| Egress windows of machine hosts that keep running | A machine host started by an older build has no second socket and no deadline, so a close for its sandbox waits behind a running command and nothing closes its window while no service runs. A `soma-netd` of an older build applies an open whose client has gone and answers a deny beside it as not assigned, so an open it is slow to apply can land after the deny. A `.deny` name a killed host left stays after a rollback, and does no harm. | [ADR 0096](0096-egress-windows-on-the-loopback-listener.md) |
| Jail leaves under a cgroup root | An older launcher holds no lock on its leaves, so they look unowned, and `JailLedger::recover` would kill what is in them. A release of an Instance that finds neither a host nor a jail record does exactly that to the leaf named after the Instance, so it ends the worker of an older machine host that still runs. A launch for such an Instance kills nothing and is refused while that leaf holds a process. An older machine host writes no jail record, and the leaf of a prepared worker it claimed has a name that cannot be derived, so a release of its Instance after it has gone answers complete without having looked at that jail. | [ADR 0085](0085-jail-leaf-ownership-lock.md), [ADR 0098](0098-volume-destroy-names-its-instance-and-launch-ownership-switch.md) |
| Captures under a checkpoint root | A machine host of an older build holds no lock on the directory it captures into, so a new process renames it away and removes it while it is being filled; that checkpoint fails and can be taken again. | [ADR 0058](0058-resident-checkpoints.md) |
| Staging under `.incoming` of a prepared store | An older publisher holds no lock on its staging directory, so the next publish of a new build removes it while it is being filled. | [ADR 0113](0113-prepared-publish-bounds-sparse-holes-and-locks-its-staging.md) |
| The `soma-hostd` socket path | An older daemon takes no lock beside its socket, so a new daemon can replace the socket of one that is between its bind and its listen. | [ADR 0109](0109-hostd-launch-starts-its-worker-and-one-daemon-serves-a-socket-path.md) |
| The `soma-hostd` pool ledger | An older daemon ignores `owner.lock`, `operations.retired` and `retired.workers`, so two builds on one ledger reconcile each other's workers, after a rollback a late replay of a retired operation can be granted a second worker, and after a rollback over an interrupted retirement the older daemon reconciles the half-removed workers as open ones until the new build opens the ledger again and removes them. An older daemon writes Running records, if any, with no boot and no shape file, so such an Instance is kept across a reboot and counted at the configured shape. | [ADR 0031](0031-persistent-host-runtime-ownership.md), amendment, [ADR 0109](0109-hostd-launch-starts-its-worker-and-one-daemon-serves-a-socket-path.md) |
| Volume owner records of `soma-api` | An older service writes the record before the host daemon has accepted the attach, so one killed meanwhile can leave a record for a tenant that was refused; it stands until the state directory is cleared or the platform acts on the volume. | [ADR 0053](0053-durable-data-volume.md) |
| Sandbox and volume owner records of `soma-api` | An older service takes and heeds no lock for the identity a request works on, so its sweep can forget the owner of a launch of the new service that has no record yet, and the new service's sweep that of a launch in flight in the older one. The tenant is then shut out of its running sandbox, and another tenant that names the identity could take it. | [ADR 0055](0055-release-terminal-machine-records.md) |
| The volume root of `soma-hostd` | A start takes back every create that did not end. An older daemon takes no lock on its pool ledger, so a create it is still working on is removed under it by the start of a new one. Two daemons of this build with different ledgers on one volume root do the same. | [ADR 0053](0053-durable-data-volume.md) |
| Unanswered restores on the volume root of `soma-hostd` | An older daemon refuses to revert a restore this build detached, and answers the request that reverts one without its checkpoint as unknown, so a staged replacement keeps its volume busy until a daemon of this build starts in a later boot. | [ADR 0063](0063-portable-resident-recovery.md) |
| The `soma-netd` state root | The ledger's retention and the recovered endpoints rest on one broker for one state root; an older broker reads no `.ports` file and prunes nothing. | [ADR 0083](0083-network-ledger-retention-and-port-records.md) |
| Host firewall tables of bundles an older `soma-netd` prepared | A bundle keeps the host table it was prepared with, and reconciliation reports it as consistent. After the upgrade the published ports of a sandbox that was already running still time out for a client with a private address, 100.64.0.0/10 included. Launch such a sandbox again. | [ADR 0038](0038-published-ports-become-reachable-only-at-activation.md) |

Four further effects of an upgrade or a rollback are not two processes misreading shared state.

- `soma-hostd`: an Instance an older daemon launched has no Running record, and the first start of the new build tears its worker down as an interrupted Launch (ADR 0109, read from the code).
  Upgrade the daemon when it owns no Instance.
- Runner lifetimes: an older runner neither reads nor writes the lifetime ledger, so after a rollback and a second upgrade the entries on disk are stale.
  Clear `lifetimes/` in the journal directory before starting the new build again ([ADR 0116](0116-runner-project-scope-and-lifetime-ledger.md)).
- Guest agent and `soma-vmm` worker: a Generation keeps the agent it was built with and a running worker keeps its binary, so the rules of [ADR 0084](0084-guest-operation-replay-window.md), [ADR 0106](0106-a-command-ends-when-its-group-lets-go-of-its-output.md) and [ADR 0107](0107-jail-drops-supplementary-groups-and-worker-has-no-request-bound.md) reach a sandbox only when its Generation is rebuilt or its worker replaced.
- Runner and machine hosts: a runner from before the stream limit waits for a slow reader without one, and a machine host of this build that keeps running gives such a caller up after two and a half minutes.
  After a rollback of the runner alone, an HTTP client that holds one command stream for longer in total costs its owner the running sandbox.
  End the machine hosts of this build before the older runner serves ([ADR 0049](0049-incremental-command-output.md)).

The control plane order for the platform-only routes is a separate matter and is in ADR 0115 under "Deployment order".
[ADR 0114](0114-mcp-backend-choice-and-a-stop-that-may-be-sent-again.md) records which sandboxes `soma` and `soma-mcp` no longer reach by default after an upgrade.

Decide whether the rule above is enough, or whether a new build should refuse to start beside an older one, which needs a marker the older build already writes or a new prefix for the shared names.

## Remaining items with no decision needed

These were found while the records above were written and are not yet fixed.

- After a host reboot that clears the state directory, a tenant's volume is answered `VolumeMissing` to it on every route but an attach until it attaches the volume again, so gate 2 of the persistence gate is expected to fail on such a host (ADRs 0053 and 0106).
- A guest that mounts a file system one of its own processes serves (FUSE) over a path the guest agent reads or writes, such as `/etc` or `/run/soma`, can hold its own agent until the host's limits end the session or the machine (ADR 0106).
- The timeout of a command can kill a daemon that an earlier command started in the same 10 ms tick, because the two start times read alike (ADR 0106).
- After a runner restart, a fork of a sandbox created with another image than the runner's configured one must state `image`, because the durable record does not hold it (ADR 0093).
- A repeated suspension whose Suspension is no longer held is answered a retryable `500` by the loopback API, although no repeat changes it (ADR 0108).
- A tenant's repeat of a volume destroy whose answer was lost is answered `404 VolumeMissing`, and after a reboot the same answer may name a volume that still exists, because no durable record says what a tenant destroyed (ADR 0098).
- The daemon compares the tenant of a volume attach only; a detach, a destroy and a start carry none (ADR 0053).
- A `soma-hostd` whose volume root is not on its encrypted mount says that no volume belongs to an Instance, so a create or an attach that fails there can forget an owner that a volume on the unmounted disk relies on; keeping it needs an answer that says the host cannot tell (ADR 0053).
- A volume whose sidecar cannot be read is kept on the host and refused for every tenant until an operator restores the sidecar and restarts `soma-hostd`; no request removes it (ADR 0053).
- An interrupted volume create whose leftovers `soma-hostd` could not remove when it started keeps its id busy until the next start, and a destroy of it can blame the sidecar (ADR 0053).
- The capacity of an Instance whose teardown was incomplete stays counted until `soma-hostd` restarts, and is no longer counted afterwards although something of the worker may be left (ADR 0109).
- A destroyed Instance whose end `soma-hostd` could not write is answered incomplete and is listed as running after a restart in the same boot, until it is destroyed again (ADR 0109).
- A bundle of a failed Launch stays assigned when `soma-netd` stops before the release got its turn, or when its teardown was not complete, because nobody asks for it again (ADR 0083).
- A sandbox reached through the wrong backend is refused as a state-store failure of kind `Corrupt`, which reads as a damaged store (ADR 0114).
- The verification gate of [ADR 0034](0034-per-sandbox-state-and-suspension.md) that asks for two concurrent resumes of one Suspension contradicts the code, which resumes a Suspension once (ADR 0108).
- A sandbox whose Generation declares a volume cannot be suspended: it is refused and runs on, because a Suspension carries no volume data ([ADR 0034](0034-per-sandbox-state-and-suspension.md)).
  Decide whether a Suspension should carry its volume or resume over it.
- A suspension checks for free room and reserves none, so a disk that other writers fill between that check and the end of the seal still costs the sandbox and its state.
  Its allowance for what the guest flushes last is no strict bound either, and guest memory is counted at its full size, so a suspension of an idle sandbox can be refused that would have fitted.
  Closing the first needs a reservation (ADR 0034).
- A host whose clock is far ahead still destroys Suspensions that have not expired, once it has been up for ten minutes or when the clock jumps while it runs (ADR 0034).
  Decide whether an expired Suspension may be kept for a grace period, so that a wrong clock can be corrected first.
- A host that does not set `SOMA_SUSPENSION_ENCRYPTED_MOUNT` is not asked whether its suspension store is on an encrypted disk, and stages guest memory in the clear on one that is not (ADR 0034).
  Decide whether a production host must set it, which refuses suspensions on hosts that carry them out today.
  No suspension of a sandbox with an activated network has run on a KVM host since the host lowers its link gate for one.
- No test was found for the two `409` answers of a resize (ADR 0111).
- The seven Docker lifecycle tests in `crates/soma-local/tests/docker_lifecycle.rs` are ignored without a Docker daemon and no gate runs them.
- A launch the backend itself failed settles as `NeverRan` once its cleanup is complete, which says no machine was published and not that no guest ran: a launch whose guest booted and failed its readiness settles the same as one the backend refused before it built anything.
  The record keeps neither the failure's kind nor how far a backend that failed came, and the `Backend` trait has no contract for it, so telling them apart needs a new backend interface (ADR 0105).
- The machine host's own deadline for an egress window is the fifteen minute ceiling and not the caller's `ttl_ms`, because an open does not carry it (ADR 0096).
- A network bundle whose release the broker did not confirm is forgotten when its machine host is killed, gives up after ten minutes or refused the launch, and a later destroy, or the retention sweep over the record of a suspension, then takes the release for complete; naming the bundle to a later process needs a durable record beside the host's socket (ADR 0096).
- A network bundle still owed from before a guest restart is asked for again only when the restarted machine ends, and is lost with its machine host if that is killed first (ADR 0096).
- On the macOS development backend a release that deleted the container and then could not verify its published ports fails once, and the same release sent again finds no container and reads as complete with the ports still unverified; the ports are known only from the container that is gone (ADR 0108).
- A repeated prepared compile is answered with the installed entry although the host's guest kernel or guest agent has changed since; whether such a repeat should replace the entry is undecided (ADR 0094).
- No test drives a workspace start that a termination claimed, and none drives the file store's turn from two processes (ADR 0105).
- No test restores a guest from a Suspension: the resume tests use a test backend, and none stops a resume between noting its mark as `unsure` and launching (ADR 0105).
- At the runner's recovery, a sandbox whose deny the host answers while still open is logged and never asked again, because the runner records a deny as owed only for a failed open (ADR 0096).
- An automatic host port of a network assignment written before ports were recorded is unknown to the ledger, so a later claim can still be given it; closing that needs the port read back from the kernel's translation table (ADR 0083).
- A jail leaves no record beside a socket when its host is killed between building it and writing the record, when it is prewarmed for no Instance, and when the process holds its own machine (ADR 0098).
- The sync of a jail record adds to every launch of a jailed machine in a machine host, and its cost was not measured (ADR 0098).
- The line of `LocalRuntime::destroy_machine` that refuses a destroy whose checkpoint listing failed has no test, because a runtime with hosted machines cannot be opened without KVM (ADR 0104).
- A runner sandbox whose machine crashed or powered itself off keeps its record, and its place under its tenant's share, until its lifetime ends or its owner destroys it.
  Decide whether the runner should end it at once, which gives the place back but answers a read with not found, where it now says `stopped` with the reason and can be restored in place (ADR 0102).
- A restore and a fork on the public runner are bounded by the create limit and by no tenant's share of the workers (ADR 0115).
- A guest that restarts itself is started again by its host from its Generation alone, so a machine that was restored, forked or resumed, or whose volume was detached meanwhile, is ended and reads as lost instead (ADR 0090).
  Decide whether such a machine should be started again on the disk it had.
- A Docker container created for the `eco` tier was never started, so the weight the kernel gives it was not observed (ADR 0092).
- The limits of 16,384 open connections for each direction of a guest and of 200 new ones outward each second are the same on every host and are not compared with the host's `nf_conntrack_max`, so with the usual 262,144 entries about six guests at every limit can still fill the table (ADR 0012).
  The rate of new connections on a published port is not limited, because that would refuse a busy service its clients.
  Opening egress again with another DNS state counts from zero while the earlier flows stay tracked.
  Decide the limits, whether the network profile should carry it, and what maximum a host must have.
