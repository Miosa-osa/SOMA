# 0105 - Bounded termination waits, stops that end commands, and launch settlement

Status: Proposed

## Context

[ADR 0115](0115-platform-only-host-routes-and-admission-refusals.md) bounds how long a stop, a suspension or a destroy holds a pooled facade, and records the HTTP answers.
The fixes that made that true added public items to the `soma` and `soma-local` crates, and changed what one backend answer means.
A review found that no decision recorded them, although a public interface and a trust assumption change only with one.

The same round changed how a resume from a Suspension that died before it could answer is settled.
The first form read "an Instance ran" from the phase of the Instance's record alone.
A second review found that a record can be of another launch of the same identity than the one the Suspension was marked for.
A launch over a stopped record that fails puts the stopped record back, and that record tells of the machine stopped earlier.
A Suspension was destroyed on that reading, although no machine had ever run from it.

## Decision

### A termination may be given a bound on its wait for the Instance turn

`Engine::bound_termination_wait(wait)` makes every stop, suspension and destroy of that engine give up once it has waited `wait` for the Instance turn.
One that gives up fails with `ManagedFailure::StateStore(StateStoreFailureKind::Conflict)` and may be sent again.
`LocalRuntime::bound_termination_wait` sets the same bound on the runtime's engine.
An engine that is never given a bound waits as before.

A stop that waits for commands, or a suspension, that gave up changed neither the record nor the machine; what the loopback API asks of a sandbox's memory before it suspends is apart from this (ADR 0115).
A destroy, and a stop that ends commands, are answered from the record they read as they give up, as the section on what such a termination answers records.
An earlier revision of this decision said such a termination "had already recorded that the Instance is ending".
That was false behind a launch, behind another stop that then failed, and over a record that was absent or of an ended Instance.

A destroy, and a stop that ends commands, do not ask for the turn once and wait.
They read the record, claim what it names, and ask for the turn for 50 milliseconds at a time, reading the record again before each ask (`termination_turn` in `crates/soma/src/engine/managed_termination/turn.rs`).
A machine that a launch publishes while they wait is therefore recorded as ending at once, and a command that took the turn first has its machine released under it instead of being waited for.
Before, the claim ran once, so a command that won the turn as a launch let go of it kept the destroy waiting for its whole bound.
An engine with no bound waits the same way, slice after slice and without an end, through `StateStore::turn_within` and no longer through one call of `StateStore::turn`.
On a store that keeps the default `turn_within` the first ask waits as `turn` does, so there nothing is read again while it waits.

### A termination that stops waiting answers from the record

A destroy, and a stop that ends commands, that stops waiting for the turn fails with the store's `Conflict` only when the record then says the Instance is ending.

- A machine that was active is recorded as being destroyed, or stopped, as before.
- A machine a termination of another kind was still ending, a stop or a suspension behind a destroy or a suspension behind a stop, is claimed from it, under this operation.
  That operation's own writes are against the revision the claim replaced, so when its cleanup fails it cannot put the machine back to active.
  When its cleanup succeeds it fails to record itself and answers a store conflict, and the claiming request sent again records the end.
  A stop never claims from a destroy, and neither claims from one of its own kind: it answers the store's `Conflict` and leaves the record to the one that is ending the machine.
  A destroy that keeps published checkpoints is a destroy until its end is recorded, so it claims and is left alone as any other destroy is.
  As first built a destroy, or a stop that ends commands, did take the record of another of its kind, which then released the machine and could not record it, so both callers were told that they had failed.
  The limit that leaves: when the first one's cleanup fails it puts the machine back to active, and the second, which was answered `Conflict`, has to be sent again to end it.
  As first built that included a destroy that keeps checkpoints behind a plain stop, because it was sent as a stop.
- A launch still in flight is marked: its launching record gains `ending: true`.
  The launch holds the turn, so its publishing write is the only thing the mark can meet, and that write is against the revision the mark replaced.
  The launch releases the machine it built, ends its own record at the mark, and answers `RunFailureKind::LaunchClaimed`, a new variant of that public enum.
  A create is recorded as a launch that failed, and the identical create sent again is answered with that failure's receipt.
  A restore or a workspace start puts back the stopped record it was launched over.
  A claim that lands before the backend fails is ended the same way, under the backend's own failure: the stopped record is put back, or the record is released when the launch was refused for want of a prepared machine, and a destroy sent after that release answers `MachineNotFound`.
  Before, either write met the mark's revision, failed, and left the record launching.
- No record is answered `ManagedStateError::MachineNotFound`.
- The record of an Instance that has ended, and an imported recovery, are decided exactly as under the turn and written against the revision read.
  Deciding them needs no turn: nothing in them says an operation is under way, and nothing is asked of the backend.
  Whoever holds the turn and read the same record first loses its own write and is refused.

The mark can also land while the same create sent again rolls back what its first attempt left launching.
That repeat asks the backend for no machine, ends its record at the mark and answers `RunFailureKind::LaunchClaimed`.
As built before, it answered the raw store conflict and left the record launching and marked.
A marked repeat that is refused for want of a prepared machine ends its record as a failed launch too, where it left it launching and marked.

A claimed launch whose rollback is incomplete, whose storage does not reconcile, or whose process died stays launching and marked.
No launch is admitted over a marked record: the same create sent again, a restore and a workspace start are refused with `ManagedStateError::OperationConflict` by a caller that gets the turn.
While the claimed launch is still in flight it holds the turn, and the same launch sent again is answered `ManagedStateError::RecoveryRequired` from the record, as over any launch in flight.
A command, a filesystem call and a terminal call answer `RecoveryRequired` for it, as for any record left launching.
A destroy rolls it back and records itself.
A destroy over a launch made over a stopped record, or over an imported recovery ([ADR 0066](0066-recover-a-checkpoint-on-a-replacement-broker.md)), rolls it back too, and only then asks whether the Instance keeps checkpoints.
One that does is answered as the stop below, and the destroy marks the record itself when nothing had, because it holds the turn and the launch is therefore dead.
As first built it asked before the rollback, so a capture answered by the machine host of that launch between the two was left under an Instance recorded as destroyed.
As built before, it was refused with `RecoveryRequired` for as long as the record was unmarked and the same start was not sent again.
A stop finishes it only when it was launched over a stopped record or an imported recovery: it runs the rollback, answers with the stop the Instance was started from, and leaves the record as it is.
An imported recovery has no such stop, so the receipt is made for the request: a stop under its own operation, whose launch and network were `not_reached`, which the receipt contract now accepts of a stop as it did of a destroy.
As first built that termination was refused with `ManagedStateError::MachineStopped`, a destroy that keeps the imported checkpoint included, however often it was sent.
The same start sent again then reconciles what it staged, puts the earlier record back and is refused with `ManagedStateError::OperationConflict`.
That needs the volume of a restore already published to the volume store to be as the restore left it.
The API leaves it so: after such a stop or destroy it detaches nothing, because the record is still launching, and the stop of a sandbox with a volume is therefore answered `409 volume_requires_stopped_sandbox`.
As first built a create that names the volume, or an attach that moved it to another Instance, opened it all the same, and the start sent again then answered `RecoveryRequired` for good.
Both are now refused from the record first; [ADR 0063](0063-portable-resident-recovery.md) says how, and lists what can still make the reconciliation impossible.
A stop of a marked create answers `ManagedStateError::RecoveryRequired`, as it does of any launch left unfinished, and a destroy ends it.

What these answers do not promise is in Limits.

### A stop may end a running command

`StopMachineRequest::ending_commands()` asks for a stop that does not wait for a command the Instance is running.
It claims the record without the turn, as a destroy does, and is recorded as a stop.
It is still a stop, so it does not finish an interrupted destroy.
`LocalRuntime::destroy_machine` used it for an Instance with published checkpoints until the section below replaced that.
The backend is asked for that release as `CleanupReason::ForcedDestroy`, so the guest is not given the time a stop has to write what it holds (ADR 0090).
As first built it was asked as a graceful stop, and a guest that never answered would have held a destroy sent this way, and the runner's reaper with it, for five minutes.
What the guest had not written to a durable volume is lost, as with every destroy.
The receipt still says `stopped`, now with the cleanup method `forced`.
The receipt contract therefore accepts `forced` under `stopped`, which it refused before.
The engine still refuses it of a stop that does not end commands.

### Whether a destroy keeps the Instance is decided when its machine is gone

A destroy of an Instance with published checkpoints is recorded as a stop, because its checkpoints are restored from that record.
As built before, the local runtime listed the checkpoints once, before the destroy, and sent either a destroy or a stop that ends commands.
A capture takes no Instance turn, so one could publish after that listing.
The destroy then listed again and deleted what it found, a checkpoint whose caller had been answered included.
And a destroy that was interrupted before its end was recorded left a record a stop may not finish, so once a checkpoint was published every later destroy was refused with `OperationConflict`.

`Engine::destroy_machine_unless_kept(request, keeps)` replaces both (`crates/soma/src/engine/managed_termination/kept.rs`).

- It is a destroy until its end is recorded: it claims, waits, releases and finishes an interrupted termination as `destroy_machine` does.
- `keeps` is asked once before anything is ended, and only its failure matters then: it refuses the destroy.
- It is asked again after the backend confirmed the release, and when it says that something was published the end is recorded as `stopped`, under the destroy's identity.
  Nothing can capture from a machine that is gone, so that answer stands.
- Over the record of an Instance that has ended it is asked at once, and a kept Instance is answered as a stop answers it.
  Over a launch left launching it is asked after the rollback, as above.
- A listing that fails after the release records the Instance as stopped and fails the destroy with the store's `Unavailable`, so the destroy sent again asks once more.
- An Instance whose launch never published a machine is asked about the same way, because an earlier machine of the identity may have published checkpoints.
  A kept one is answered as `stopped` and its record is that of the failed launch: nothing is restored from it, another create may replace it, and the destroy sent again once the checkpoints are discarded ends it.
  As first built such an Instance was destroyed whatever was published, and the owner was forgotten with the record while the checkpoints stayed.

`LocalRuntime::destroy_machine` no longer deletes any published checkpoint.
It only finishes discards that somebody asked for earlier ([ADR 0104](0104-a-kept-destroy-is-finished-by-its-repeat-and-by-its-retired-checkpoints.md)).
`MachineDestroy::from_stop` had no other use and is removed.

The record therefore says that the Instance is being destroyed until its end is recorded, and after an interrupted destroy until the next one.
A fork, `Engine::restore_owner` and `Engine::recorded_shape` read such a record as they read that of a running or a stopping machine (`DurableMachine::checkpoint_source` in `crates/soma/src/engine/machine_state/durable.rs`), because a destroy discards no published checkpoint.
They read the record of an Instance whose command took its machine down the same way, because that record is kept for its checkpoints too ([ADR 0055](0055-release-terminal-machine-records.md)); a restore is refused over it until a stop or a destroy has been recorded.
A fork still fails when the checkpoint it names is not published.
As first built they read it as no source, so a fork from a kept checkpoint, or its removal, was answered that it did not exist for as long as the destroy took.

The alternative was to exclude captures once a destroy has claimed.
It was not chosen because a capture would have to take the Instance turn, which it can hold for a quarter of an hour, or read a record it does not read today.

The limits:

- An import of a checkpoint is not a capture and needs no machine, so one that was authorized before the destroy, or while it is under way, can install after that answer.
  Its files then stay under an Instance that is recorded as destroyed: it can be listed and discarded, and not restored.
- A capture of a machine whose create never published its record keeps its files the same way.
  A start over a stopped record is not such a create: the Instance is kept, as above.
- A kept Instance whose record stays launching is no source of a fork until the same start sent again has put the earlier record back.
  A start whose storage cannot be reconciled ([ADR 0063](0063-portable-resident-recovery.md)) never does, and such an Instance is ended by a destroy after its checkpoints are discarded.
- A destroy that keeps nothing over such a record asks the backend to revert what the start staged, through `Backend::settle_checkpoint_launch`, a new trait method whose default does nothing.
  Its failure as `VolumeBusy`, which says that the same call may succeed later, fails the destroy and leaves the record launching, so the destroy sent again, or the runner's reaper, asks once more.
  Any other failure is one the store would repeat, and does not fail the destroy.
  As first built no failure did, and the record that could have asked again was replaced.
- A restore whose checkpoint cannot be opened is refused before the stopped record is replaced (`Backend::check_checkpoint`), so it leaves nothing to settle.
  `Backend::checkpoint_launch_recorded` tells the backend that a same-Instance restore is recorded as running; the default of both does nothing.
- An imported recovery that nothing was launched over holds no machine, and a stop or a destroy of it is refused with `ManagedStateError::MachineStopped`, as before.

### A backend says whether it delivers a command's context

`Backend::delivers_command_context` is a new trait method whose default answers `true`.
A backend that answers `false` refuses a command that carries an environment, a working directory, a user or standard input as `BackendFailureKind::Unsupported` before it addresses the machine, and the engine keeps the sandbox.
From a backend that answers `true`, `Unsupported` to a command means the machine can no longer be served, and the engine releases the sandbox.

This changes the meaning of `Unsupported` for every backend written outside this repository.
One that refuses contexts and keeps the default now loses its sandbox to the first such command.
It must override the method to answer `false`.

### A record left executing is recovered only by the backend that holds its machine

A destroy, or a stop that ends commands, that finds a record left executing asks the backend to release the machine.
When the record names another backend kind than the engine's own, the engine answers `StateStoreFailureKind::Corrupt` and leaves the record as it was.
Before, the other backend was asked to release a machine it never had, and its answer ended the record.

The same check now covers three more records (`never_launched.rs` and `admission.rs` in `crates/soma/src/engine/managed_termination`).
A destroy of a record left launching rolls back what the launch built, so it is refused the same way to an engine of another backend kind than the launch intent names.
As built before, that destroy went ahead: a backend that owns nothing of the Instance answered that it owned nothing, the answer read as a finished rollback, and a machine that still ran was recorded as destroyed.
A destroy of a record whose launch failed is refused the same way, although nothing is asked of any backend for it, because an engine never ends a record of a backend it is not.
A termination sent again under its own operation identity against a record left `Terminating` is refused the same way, where the cleanup used to be asked of the wrong backend.
In each case the record is left as it was for the backend it names.

### The writes around a command are tried again

A record left executing says that the process running the command is gone, and the next command, or a destroy, releases the machine for it.
As built before, one failed write at the end of a command left that record, so a full disk for a moment cost a sandbox whose command had ended well.

The write that begins a command and the write that ends one are now tried up to six times over about three seconds while the store answers `Unavailable`, with the Instance turn still held (`persist_machine` in `crates/soma/src/engine/managed_state.rs`).
A failed attempt can have published its record before it failed, and nothing then says that the record is on the disk.
Every later attempt therefore reads the record first, and when it finds the one it was writing it writes it once more, at the revision it found.
So a write is reported as made only when the store answered that attempt with success.
As first built, the record found that way was taken for the success of the write, although the store had just failed to make it durable.
A store that fails for longer than that leaves the record executing as before, and the next command releases the machine: the engine cannot tell that record from one of a process that died.

The write that puts a termination back to active is tried again the same way: after a suspension the backend refused, one whose turn never came, and a cleanup that did not complete.
As first built it was tried once and its failure was dropped, so a caller was told that its sandbox was kept while the record still said it was ending: every command answered `RecoveryRequired`, and only the same suspension, a stop or a destroy got past it.
A suspension whose record cannot be put back now fails with the store's failure and not with the refusal.
The machine runs on, and the same suspension sent again once the store answers takes it up and puts the record back.
When a destroy, or a stop that ends commands, has claimed the record meanwhile, the failure is the store's `Conflict`.
The same suspension sent again is then refused with `ManagedStateError::OperationConflict`, and the claiming request sent again, or any other destroy, ends the machine.
A cleanup that did not complete keeps its own failure as the answer, because a later stop or destroy takes such a record over.

The write that ends a suspension whose machine was read is tried again the same way.
As first built it was tried once, after the machine was gone, and one failed write threw the capture away.
When the store fails for longer, the engine's failure carries a receipt that says `suspended`, and the local runtime answers `SuspensionFailure::Unsealed`, whose `ended` is true.
The Instance has ended and its memory is lost; before, the failure read as one that may have left the sandbox running.
The write that ends a stop or a destroy is still tried once, because nothing is lost with it: the record stays terminating and the next one finishes it.

### A launch holds the Instance turn

A launch, a restore, a fork and a workspace start take the Instance turn before they are admitted and hold it until they answer.
Before, a launch held no turn: a destroy that read the record between the launch's first write and the backend's answer rolled back a machine that was not built yet, recorded the Instance as destroyed, and left the machine the backend then built running under no record.
A destroy, a stop or a suspension sent during a launch now waits for the turn, or gives up with the store's `Conflict` on an engine with a bound, and a destroy that gets the turn after the launch published releases the machine the launch built.
A termination that finds a record left launching while it holds the turn therefore knows the process that launched it is gone, as it knows of a record left executing.
A launch asks for the turn with a wait of zero and, when the turn is held, answers from the record without writing or releasing anything.
It never waits behind a machine or another launch.
The one record it waits over is that of an Instance that has ended, or of an imported recovery: whoever holds the turn there is reading the record, replacing it, or asking the backend for a release that is still owed, so the launch asks again every 20 milliseconds for at most 2 seconds, and answers `ManagedStateError::RecoveryRequired` when the turn is still held after that (`launch_turn` in `crates/soma/src/engine/managed_launch/turn.rs`).
As first built on this branch, a launch answered `OperationConflict` from such a record at once, so a start that met a command being refused by a stopped Instance, for the one read that refusal takes, was itself refused with a conflict nobody retries, where a build from before a launch took the turn admitted it.
The failure a launch has just recorded for the same request is still answered at once, as `ReplayUnavailable`, except to a resume.
A resume waits for the turn as above instead, because over its own recorded failure it is launched again.
[ADR 0091](0091-unfinished-operations-answer-operation-in-progress.md) lists those answers and what a command, a filesystem call and a terminal call are answered during a launch.
A launch whose publishing write fails for any other reason rolls its machine back too, because its caller is told that it failed.
The record of a fresh launch stays launching over no machine, because the answer says that the same launch may be sent again: that launch is admitted and starts a new machine, and a destroy ends the record.
A start of a stopped Instance puts the stopped record back.
When the store refuses that write as well, the start stays launching, and the same start sent again or a destroy settles it.
When the write that failed had landed and the store refuses to take it back, the record stays running over a machine that is gone, until a destroy.
As first built, the machine ran on under a record left launching until one of those was asked for.

### A launch is settled by the record of that launch

`Engine::launch_settlement(instance, launch)` reads what became of one launch, named by its operation identity, from the Instance's durable record, and answers a `LaunchSettlement`.

- `NoRecord`: the store holds no record of the Instance.
- `Ran`: the record's machine was launched by `launch`, whether it still runs or has ended, or was stopped and has another launch over it.
- `NeverRan`: the record holds the intent of `launch` and ended from that launch's own failure with its cleanup complete, the backend never answered it with a machine, and the launch that failed was not admitted over an earlier attempt of itself.
- `Unsettled`: anything else, which includes a record of any other launch of the same Instance, a record left launching, a record of that launch that a destroy ended, whether it was launching or had failed, the failure of a launch that was sent again over an attempt whose outcome was never recorded, and the failure of a launch whose machine the backend had answered with and the engine then released: one a termination claimed, and one whose answer did not match what was asked.

A record left launching answers `Unsettled` whatever the backend says of its host.
The record is written before the backend is asked for a machine and published after it answered, so a launch whose process died after the backend answered, or whose store refused every write after that, leaves the same record over a machine that ran.
As first built, a record left launching whose host the backend reported absent answered `NeverRan`, and a Suspension whose resume had run could be resumed a second time.
The same launch sent again over a record left launching rolls back whatever the first attempt left, which may be a machine that ran.
As built in the round after, a repeat that then failed recorded the launch's own failure with its cleanup complete and answered `NeverRan`, and a repeat refused for want of a prepared machine released the record and answered `NoRecord`, so the same Suspension could again be resumed a second time.
A launch is now admitted with a mark when the record it replaces or rolls back already tells of the same launch operation without saying it never ran: a record left launching, a machine that operation launched, a destroy of either, or a failure that carries the mark.
A marked launch that fails records the mark on its failed record, `relaunched`, and that record answers `Unsettled`.
A marked launch refused for want of a prepared machine leaves its record launching instead of releasing it, which is the one exception to the release ADR 0102 describes: the same operation is still admitted again, and a different operation is refused until the record is destroyed.
The mark is a field older builds do not know, and they refuse a record that carries it as corrupt.
A launch that fails after the backend answered it with a machine records the same mark.
As built before, a resume that a termination claimed after its guest had started from the suspended memory settled as `NeverRan`, and another operation could resume the same Suspension.
Only the same resume sent again and producing a machine settles such a launch, as `Ran`, which spends the Suspension.
A destroy of the Instance followed by the release of its record still answers `NoRecord`: the engine keeps nothing of a released record.
The local runtime therefore does not read `NoRecord` as a launch that never ran, as the next section records.

`Engine::resume_settlement(instance, launch, suspension_id)` answers the same for a launch that resumed one Suspension, and `Unsettled` for a record of that operation that does not name it.

### A resume is recorded with the Suspension it resumes

`LaunchMachineRequest::with_resume` takes the identity of the Suspension beside the directory it was decrypted into, and the launch fingerprint of a resume carries it.
A resume that reuses the operation and Instance another Suspension was resumed under, or a plain launch used, is therefore another request and is refused, with its own Suspension whole.
Before, it was answered with the other one's machine, and its own Suspension was destroyed as spent.
The identity joins only the fingerprint of a resume, so every other launch keeps the fingerprint it was recorded under and is replayed as before.

A resume from a Suspension that died before it could answer is settled from `resume_settlement`.
`Ran` destroys the Suspension, `NeverRan` leaves it whole for the next resume, and `Unsettled` and `NoRecord` keep it and answer every other resume as busy.
The same resume sent again, with the same operation and Instance, is not refused as busy: the engine replays or finishes it.
It is never launched again over a record that says its operation already produced a machine, whether that machine runs, is lost with its host, or has ended.
The exact request that was recorded is replayed while the record is active; any other form of it, such as one that changes only `keep_alive`, is refused as `MachineAlreadyExists` over an active record and as `OperationConflict` over an ended one.
A launch that resumes nothing still boots a lost machine again.

`NoRecord` under a mark is not a launch that never ran.
The mark is written before the launch and cleared when the launch itself reports that it left nothing, so a mark that is still there belongs to a launch nobody saw the end of.
Its record may never have been written, or the launch ran, was left launching by a publishing write that failed, was destroyed, and had its record released, and nothing tells those apart.
As built in the two rounds before, `NoRecord` left the Suspension whole, and the left-launching-then-destroyed-then-released sequence let the same memory and secrets resume a second time as another Instance.
`settled` in `crates/soma-local/src/runtime/suspension/here.rs` is where this is decided.

The same resume sent again over a mark that does not settle is taken up, as before, and over a record left launching, a failed one or no record it may launch again from the same members under the same Instance identity.
A failed record is launched over only when nothing of that attempt is still owed to the backend, and its failure is not replayed to a resume, unlike to a create.
As first built it was replayed, so a resume whose repeat had failed could never settle its own mark, and the Suspension stayed busy until something released the record.
Before it launches, the mark is noted as `unsure`, durably.
A repeat that is admitted over no record and then fails leaves a record that answers `NeverRan` of the repeat, and the note is what keeps that from being read as an answer about the attempt before it.
An `unsure` mark is settled only by `Ran`.
The failure of a resume clears the mark only when the backend itself failed the launch, or the launch never reached the backend.
A failure after the backend answered with a machine, and one whose own record could not be written, leave it.
The failure of a repeat no longer clears the mark either, unless the record already said `NeverRan` of the earlier attempt before the repeat began.

A Suspension kept this way ends in one of three ways: the same resume is sent again and produces a machine, the Suspension is destroyed by its owner, or it expires and the sweep removes it.

A resumed Suspension is destroyed also when the note that its launch ran cannot be written.
Both failures go to the log, and a Suspension that could be neither noted nor destroyed stays, with its mark, until another resume or a new runtime settles it or it expires.

As first built in this round, the method took the Instance alone and answered `Ran` for every record whose machine had run under any launch.
It was changed before any release carried it.

## Limits

These are stated, not fixed.

- The bound holds only on a store that overrides `StateStore::turn_within`.
  The method's default waits for the turn without a bound.
  The file store and the in-memory store override it.
  A launch asks for the turn through the same method, so on a store that keeps the default a create waits behind whatever holds the Instance.
  On such a store a destroy, or a stop that ends commands, reads the record once before it waits and not again, so the claim of a machine published meanwhile waits for the turn.
- A bounded wait in the file store asks for the lock every 5 milliseconds and does not queue.
  A caller that waits without a bound, such as a command, may be served first every time, so a bounded stop behind a steady stream of commands can give up although the turn was free in between.
  A destroy, or a stop that ends commands, is what ends such an Instance.
- A destroy, and a stop that ends commands, wait in 50 millisecond slices of that bounded wait even on an engine with no bound, so on the file store they hold no place in the lock's queue either.
  What they rely on is the claim made without the turn, not their place: once the record says the machine is ending no new command is admitted, so the turn comes free when the operation in flight ends.
  On a store that keeps the default `turn_within` they queue as before.
- A launch that waits over the record of an ended Instance gives up after 2 seconds with `RecoveryRequired`, which tells its caller to ask again and does not say what holds the turn.
  A holder that keeps the turn over such a record for longer than that, which no operation of this engine does, is answered that way for as long as it holds.
- A backend whose machine answers one caller at a time cannot release the machine under a running command.
  The hosted KVM machine host is one: there a destroy waits behind the command for as long as the backend waits for a release, then fails, and is sent again.
  `crates/soma/src/engine/managed_termination/claim.rs` states this.
- A termination that stopped waiting ends what its record said when it was read, and nothing that begins later.
  A launch that holds the turn and has not written its record is, to every reader of the store, a launch that began after a destroy that found no record, and it publishes.
  A launch admitted after a claimed launch was rolled back, a new create over its failed record or a new start of the stopped record, is a new launch and is not refused because a destroy once gave up.
  A caller that must end an Instance sends the destroy again until it is answered as destroyed or as not found.
- A stop finishes a claimed start without reconciling what the start staged, because only the start holds the lease and names the checkpoint.
  Until the same start is sent again or the Instance is destroyed, such a record lists as launching and refuses every other start.
- A record keeps one launch.
  Once the record of a launch has been released, or replaced by a later launch that did not stop it first, `launch_settlement` answers `NoRecord` or `Unsettled` for it, and nothing tells whether it ran.
  A Suspension whose resume ran without marking it as spent, because the process crashed or the launch's publishing write failed, and whose Instance was then destroyed and released, is therefore kept and busy, not whole.
  The cost is the other case the engine cannot tell from it: a resume that crashed after writing its mark and before its launch was admitted leaves a Suspension that is whole and still answers every other resume as busy.
  The same resume sent again, a destroy of the Suspension, or its expiry ends that.
- `NeverRan` says that no machine was published: no caller was answered with one and no command, filesystem call or terminal call reached one.
  It does not say that no guest executed.
  Every launch the backend itself failed settles this way once its cleanup is complete: one refused before anything was built, and one whose guest booted and then failed its readiness.
  A launch the backend answered with a machine does not, whatever kept the machine from being published.
  The record keeps neither the failure's kind nor how far a backend that failed had come, and the `Backend` trait has no contract that says which launch failures come before a guest, so the engine cannot tell them apart.
  A Suspension whose resume failed after its guest had begun to run from the suspended memory is therefore left whole for the next resume.
  Whether a backend's own failed launches can have run a guest was read from `crates/soma/src/engine/managed_launch/settled.rs` and `failure.rs`, and was not traced through the KVM backend.
- A Suspension is not protected from the same resume sent again.
  A repeat over a record that says a machine was published launches nothing.
  A repeat over a record left launching rolls that machine back and launches again, and a repeat after the record was released launches again, in both cases from the same members and under the same Instance identity.
- A Suspension that settles as `Unsettled` because its Instance's record is of another launch stays busy until that record is released.
  Nothing times that out.

## Upgrade and rollback

Two rules of the engine read "this caller holds the Instance turn" as proof that an earlier process is gone.
A stop or a destroy that finds a record left `Terminating` by another operation runs that cleanup again under its own operation, and one that finds a record left `Executing` asks the backend to release the machine.

- A build from before terminations took the Instance turn ends an Instance without holding it.
  While such a process is still ending an Instance, a process of this build can win the turn, conclude that the other died, and run the same cleanup beside it.
- The settlement of an interrupted resume reads a mark that only this build writes, so a resume an older process is running has no mark and is not seen as in flight.
- The operating rule: stop every older process that uses a state root, the CLI, the MCP server and the API service alike, and wait for its requests to end, before a process of this build is started on that root, and the same in the other direction for a rollback.
- A build from before a launch took the Instance turn launches without holding it, so beside a process of this build it reopens the race between a launch and a destroy that this decision closes.
- The record of a failed launch may carry a new optional member, `relaunched`, in its launch basis, written only when it is true.
  A record without the mark is byte for byte what earlier builds wrote, and this build reads every earlier record.
  A build from before the mark refuses a record that carries it as corrupt, because the record refuses unknown fields.
  After a rollback such an Instance cannot be inspected, launched over or destroyed by the older build; it is destroyed with this build before the rollback, or its record is removed by the operator.
- A launching record may carry a new optional member, `ending`, written only when it is true, which is only on a launch that a termination claimed.
  A launching record without it is byte for byte what earlier builds wrote, and this build reads every earlier record.
  A build from before the member refuses a record that carries it as corrupt, so after a rollback, or beside this build on one state root, an older process can neither inspect, launch over nor destroy such an Instance.
  The member is short lived when the launch that was claimed is alive, because that launch replaces or releases the record as it ends.
  It outlives the launch only when the rollback was incomplete, the storage did not reconcile, or the process died; such an Instance is destroyed with this build before a rollback, or its record is removed by the operator.
- The same member is now also written for a launch whose machine the backend answered with and the engine released, so an older build refuses those records as corrupt as well.
- A resume recorded by a build from before the Suspension joined its fingerprint names none.
  The same resume sent again after an upgrade is refused, as `MachineAlreadyExists` over an active record, whether its machine still runs or is gone, and as `OperationConflict` over a record left launching or ended, and neither spends nor frees the Suspension by that record.
  Every other resume of that Suspension is answered as busy, so discard the Suspension.
  Once the Instance is destroyed and its record is released, nothing tells that a machine ran, and the same resume may launch again as the limits above say.
  In the other direction an older build refuses the repeat of a resume this build recorded while its machine runs, and launches it again when the machine is gone.
  The operating rule above, to let every resume end before the switch, avoids both.
- A destroy of an Instance with checkpoints that is interrupted now leaves its record `Terminating` as a destroy and not as a stop.
  A build from before refuses every plain destroy of such an Instance with `OperationConflict`; finish the destroy with this build before a rollback.
- The record of an Instance destroyed with its checkpoints kept may now say `stopped` with the cleanup method `forced`.
  A build from before refuses that receipt as corrupt, so after a rollback it can neither inspect, start nor destroy such an Instance; destroy it with its checkpoints discarded before the rollback.
- A record created by this build in the file store starts at a revision taken from the clock and not at one, so a write against a record that was released since cannot land on the next record of the same Instance.
  An older build reads such a record and counts on from its revision.
  A record an older build creates starts at one again, so beside such a build the protection is absent.
- The Suspension claim file may carry a new `unsure` line after the mark.
  The claim file with a mark exists only on this branch, so the only builds that read one without knowing the line are unreleased builds of this branch.
  Such a build reads `ran` only when it is the line directly after the mark (`crates/soma-local/src/suspension/custody.rs` as of commit `45888039`).
  A file that holds the mark, then `unsure`, then `ran`, which this build writes for a repeated resume that produced a machine, reads there as a launch not known to have run.
  That build then settles the mark from the Instance's record alone, and when that record has been released it leaves whole a Suspension that this build knows was spent.
  No such build was released; one must not be started on a state root this build has written.
  A build from `main` takes no claim at all, which ADR 0108 records.
- Nothing else in the record format changes, so nothing needs migrating once the older processes are gone.

Two builds on one state root at the same time were not tested.

## Consequences

- A caller of a bounded engine must treat `StateStore(Conflict)` from a stop, a suspension or a destroy as "in use, send again".
  The store reports a record another request changed first as the same conflict.
- A bounded destroy, or stop that ends commands, of an Instance with no record is answered `MachineNotFound` while another operation holds the turn, where it was answered that conflict.
  Over an ended Instance it is answered as it would be with the turn, where it was answered that conflict.
- A launch that a termination claimed fails with `RunFailureKind::LaunchClaimed`, where the machine was published.
  A caller that matches the enum exhaustively must add the variant.
  The loopback API answers it `409 state_conflict` and the command line `state_conflict`, both not retryable, and the MCP server as a conflict.
- A stop or a suspension that was still releasing a machine when a destroy gave up behind it fails with a store conflict although its cleanup may have finished, and the destroy sent again records the end.
- A suspension whose machine was read answers with its Suspension whatever the release then says.
  Its receipt is `Suspended` and may carry an incomplete cleanup, the record stays until the release is confirmed.
  A stop, a destroy, a create or a resume under the same identity, and the release of the record by the retention sweep each ask the backend again under the Instance turn (`crates/soma/src/engine/managed_termination/owed.rs`).
  The record says `Suspended` while they ask, and once the backend confirms it is the same suspension with a complete cleanup, which a stop then answers with and a destroy replaces.
  A stop or a destroy the backend does not confirm fails, and leaves the suspension on record.
  A create or a resume the backend does not confirm for answers `RecoveryRequired`, which the loopback API answers `409 operation_in_progress` to a request that states API 1.18 or later and `409 state_conflict` to any other, and once the backend confirms it launches.
  It can wait as long for the backend's answer as a destroy does.
  As first built, a create over such a record was refused as a final conflict until a destroy or the sweep had asked.
  A stop or a destroy that gives up waiting for the turn over such a record answers the store's `Conflict` and records nothing, because the Instance has already ended.
  A repeat of the suspension itself is answered from the record and asks for nothing.
  As first built, a stop, which is also what a destroy that keeps checkpoints sends, answered from the receipt as success with the release still owed, and a destroy that died while it asked left a record that a second unconfirmed release turned back to active.
  Before, an unconfirmed network release failed the suspension after the machine was gone, and the capture was thrown away.
- The loopback API answers a termination's `StateStore(Conflict)` as `429 turn_busy` to a request that states API 1.18 or later and as the retryable `500 state_store_failure` to any other, and the runner answers its destroy as `409 SANDBOX_BUSY`, as ADR 0115 records.
- A destroy that keeps checkpoints interrupts a running command and does not ask the guest to flush.
- A backend outside this repository that refuses command contexts must override `delivers_command_context`.
- A destroy, a stop or a suspension sent during a launch waits for the launch, where a destroy used to roll it back at once.
- A create, a restore or a start that finds the turn held over the record of an ended Instance waits up to 2 seconds for it and is then answered `RecoveryRequired`, where it was answered `OperationConflict` at once.
  The loopback API answers that as `409 operation_in_progress` to a request that states 1.18 or later and as `409 state_conflict` to any other (ADR 0091).
- A stop that ends commands and gives up behind a launch claims the launch, where it recorded nothing.
- A create on a store that keeps the default `StateStore::turn_within` waits behind whatever holds the Instance turn.
- A sandbox whose launch was left unfinished, or failed, is destroyed only through the backend that launched it; through another backend the destroy fails as a corrupt store and the record stays.
- An interrupted resume over an identity that another launch has since used keeps its Suspension instead of destroying it.
- An interrupted resume whose Instance has no record keeps its Suspension busy to every other resume, where it used to leave it whole.
  A caller that gets `ResourceConflict` for a resume with a new operation or Instance sends the interrupted resume again with its own operation and Instance, or destroys the Suspension.
- A failed repeat of a resume no longer frees the Suspension for another resume unless the earlier attempt's own record said it never ran.
- A resume that reuses the operation and Instance of another launch, or that is sent again over a machine that is gone, fails with `MachineAlreadyExists` or `OperationConflict`.
  The loopback API answers both `409 state_conflict`, not retryable, whatever `soma-api-version` the request states.
  It is not gated on the version, because the old answer was a success that ran one memory and its secrets twice, or that named another Suspension's machine, and the code is one the route already answered.
- `LaunchMachineRequest::with_resume` takes the Suspension's identity as a new first argument, and `Engine::resume_settlement` is new.
- `StateStore::create` must not start a record at a revision that a released record of the same Instance had, which an implementation outside this repository has to follow ([ADR 0055](0055-release-terminal-machine-records.md)).

## Evidence

Tests named here drive public interfaces with an in-memory store and a test backend, or a route double.
`a_failed_launch_over_a_stopped_record_is_not_read_as_having_run`, `a_launch_left_launching_is_not_read_as_never_ran_once_its_host_is_gone` and `a_record_of_another_launch_does_not_settle_this_one` pin the settlement, and failed against the first form of the method.
`a_destroy_over_a_launch_left_launching_does_not_settle_it_as_never_ran` pins the destroyed record.
`a_destroy_still_waiting_when_a_launch_ends_releases_the_machine_it_built` in `destroy_behind_launch.rs`, and `a_destroy_of_a_launch_left_launching_is_refused_to_another_backend`, `a_destroy_of_a_launch_that_failed_is_refused_to_another_backend` and `a_repeat_of_a_destroy_left_unfinished_is_refused_to_another_backend` in `crates/soma/tests/durable_lifecycle/launching.rs` pin the turn a launch holds and the backend check.
`a_command_keeps_its_sandbox_when_one_of_its_record_writes_fails` in `crates/soma/tests/durable_lifecycle/persistence.rs` pins the writes around a command.
`a_record_published_by_a_failed_write_is_written_again_before_it_is_reported` and `a_refused_suspension_keeps_its_sandbox_or_says_that_its_record_was_not_written` in the same file pin the record that is written once more and the one a refused suspension puts back.
`a_repeat_that_fails_over_an_attempt_that_ran_does_not_settle_the_launch_as_never_ran` and `a_repeat_refused_for_want_of_a_prepared_machine_keeps_the_record_of_an_attempt_that_ran` pin the mark.
`a_launch_left_launching_then_destroyed_then_released_never_reads_as_a_whole_suspension` and `a_repeat_that_failed_over_an_unsettled_attempt_does_not_settle_the_attempt_before_it` in `crates/soma-local/src/runtime/suspension/here/tests.rs` pin what the local runtime makes of each settlement, and `a_mark_remembers_that_its_resume_was_sent_again_over_an_unsettled_attempt` in `crates/soma-local/src/suspension/tests.rs` pins that the note outlives its writer.
They drive the function `resume_here` and `recover` decide by.
`a_resume_claimed_after_its_machine_ran_does_not_free_the_suspension`, `a_resume_under_the_identity_of_another_keeps_its_suspension` and `a_resume_the_backend_refused_leaves_the_suspension_whole` in `here/tests/flow.rs` drive the resume itself over a real suspension store, with an in-memory state store and a test backend, so no guest runs in them.
`a_resume_is_never_launched_again_over_the_machine_it_already_produced` in `crates/soma/tests/launch_settlement.rs` and `a_repeated_resume_starts_no_second_guest_once_its_machine_is_lost` in `here/tests/flow/lost.rs` pin that a resume whose machine is gone is refused without a second launch.
`a_mark_that_lands_during_the_rollback_of_a_repeat_settles_it_as_claimed` and `a_marked_repeat_that_built_nothing_ends_its_record` in `claimed_repeat.rs` pin the marked repeat.
`a_release_removes_every_revision_and_the_instance_directory` pins that a released record's revision is not used again.
`a_create_over_a_suspension_asks_for_what_it_owes_and_then_launches` in `crates/soma/tests/managed_suspend/owed.rs` pins a create over a suspension whose release is owed, with a test backend.
That test drives the store alone: no test drives a stale mark of a termination against a record that was released and created again.
`a_destroy_that_gave_up_waiting_is_answered_busy_and_finished_by_its_repeat` pins the runner's answer and failed before the change.
`an_ending_the_facade_gave_up_waiting_for_is_answered_as_the_callers_version_names_it` covers the stop, suspension and destroy routes.
`a_destroy_that_gives_up_behind_a_launch_keeps_the_launch_from_publishing` in `destroy_behind_launch.rs`, the four tests of `claimed_launch.rs` and the six of `claimed_record.rs`, all under `crates/soma/tests/durable_lifecycle`, pin what a termination that stops waiting answers and leaves, with an in-memory store and a gated test backend.
`a_destroy_behind_a_launch_ends_the_command_that_took_the_turn_first` in the first of those files forces, through a store wrapper, the order in which a command takes the turn as the launch lets go, and fails when the claim runs only once.
`a_create_over_an_ended_instance_waits_for_a_call_that_is_only_reading_its_record` in the same file pins the 2 second wait of a launch.
They cover a create and a restore; no test drives a workspace start, which is admitted through the same function as a restore.
`a_destroy_that_gives_up_behind_a_launch_claims_it_through_the_file_store` in `crates/soma-local/tests/file_store_claim.rs` drives the engine over the file store with the engine's test backend.
It uses two store handles in one process, so the advisory lock between two processes was not exercised.
`what_is_published_before_the_release_keeps_the_instance`, `an_interrupted_destroy_is_finished_when_a_checkpoint_was_published_since`, `a_listing_that_fails_never_ends_an_instance_for_good` and `a_kept_instance_left_launching_over_its_stop_can_be_destroyed`, `what_an_unfinished_start_publishes_before_its_rollback_keeps_the_instance` and `a_kept_instance_left_launching_over_an_imported_recovery_can_be_destroyed` in `crates/soma/tests/durable_lifecycle/kept.rs` pin the destroy that may keep its Instance, with a closure in the place of the checkpoint store.
`a_source_left_ending_by_a_destroy_still_vouches_for_its_checkpoints` in `fork.rs` beside it pins what an unfinished destroy leaves readable.
No test drives `LocalRuntime::destroy_machine` over real checkpoints, because that needs KVM.
`a_capture_outlives_a_failed_write_of_its_record_or_says_the_instance_has_ended` in `crates/soma-local/src/runtime/suspension/here/tests/flow/incomplete.rs` pins the write that ends a suspension.
The author of this decision did not rerun the tests of the bounded wait, of `ending_commands`, of `delivers_command_context` or of the foreign backend, which the round that added them reported as passing.
Nothing was run on KVM, and no resume was interrupted on a real host.
