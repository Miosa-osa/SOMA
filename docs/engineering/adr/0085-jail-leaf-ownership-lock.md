# 0085 - A lock on each jail leaf states its owner

Status: Proposed

## Context

A jail's cgroup leaf and root are named after the Instance, so the names are known in advance.
When a launcher died before it could reconcile, the empty leaf and root it left refused every later launch of that Instance.

Removing them by name alone is not safe.
Nothing said whether another live launcher owned the leaf, and recovery killed and removed whatever the name resolved to.
A stale owner could in the same way kill or remove a successor that had reused its name.

## Decision

A created leaf holds an exclusive advisory lock on its own cgroup directory for as long as its owner lives, in whichever process that is.
The kernel releases the lock when the owner drops it or dies.
`crates/soma-jail/src/cgroup.rs` owns the rule.

- The owner reads and writes interface files through the descriptor it holds, and removes the leaf only while the name still resolves to that same directory.
- A launch that finds its leaf name taken reclaims it only when no ledger in this process owns the name, it can take the lock, and the leaf holds no process.
  Reclaiming removes empty directories and never kills; `crates/soma-jail/src/reconcile/orphan.rs` holds it.
- `JailLedger::recover` in `crates/soma-jail/src/reconcile.rs` takes the lock first.
  When a live launcher holds it, recovery kills nothing, removes nothing, leaves the jail root alone, and returns a `Cgroup` residual with `EWOULDBLOCK`.
- Reconciliation and recovery remove the jail root before the leaf, while the leaf still reserves the name.
  If the leaf vanished under its owner, the root is reported once as a `JailRoot` residual with `ESTALE` and is left in place.

The owner's check of its own name has three answers, not two.
`CgroupLeaf::name_state` returns `NameState::Held` when the name still resolves to the directory the owner holds, `NameState::Gone` when the name is absent or resolves to a successor, and `NameState::Unknown(errno)` when the name or the held directory could not be examined.
`NameState` is exported from the crate root.
`CgroupLeaf::exists` stays and is true only for `Held`, so its `false` does not prove a release.

- `CgroupLeaf::remove` returns `CgroupError::Remove` with that errno on `Unknown`, where it used to report the leaf as removed.
- `JailLedger::reconcile` keeps the jail root owned on `Unknown`: it returns a `JailRoot` residual with that errno, removes nothing through the name, and tries again on the next call.
  `JailLedger::recover` does not claim a leaf whose name it cannot examine: it kills nothing, removes nothing, and returns the same `Cgroup` residual with `EWOULDBLOCK` as for a live owner.
  When the name stops being examinable after the claim, recovery has already removed the root and reports the leaf as a `Cgroup` residual with that errno.
- A ledger keeps its leaf after such a failed removal, as it does after any other.

The trust assumption is that every launcher that shares a cgroup root is a build that takes this lock.
The lock is advisory, so it does not restrain any other privileged process.

## Consequences

- An Instance whose launcher was killed can be launched again without an operator removing directories.
- A caller of `JailLedger::recover` during a handover between two daemons must treat the `EWOULDBLOCK` residual as "still owned", not as a failed cleanup.
  `soma-local` calls it in two places of `crates/soma-local/src/backend/kvm/jailed/release.rs`, and in both it kills what the leaf still holds.
  One is a release sent again after a teardown that was not proven.
  The other reclaims a jail whose supervisor is gone, by the leaf name its machine host recorded or the name a launch gives the leaf of its Instance ([ADR 0098](0098-volume-destroy-names-its-instance-and-launch-ownership-switch.md)).
  Neither tells the `EWOULDBLOCK` residual from another: anything but a released jail fails the cleanup, and the release is sent again.
  As first written, this record said that nothing outside the jail's own live tests called it.
- A caller that depends on the order of residuals sees the jail root before the cgroup leaf.
- A caller that read a successful `CgroupLeaf::remove`, or a pass without a `JailRoot` residual, as "released" keeps that reading; what changes is that a name which could not be examined is no longer reported that way.
  Such a caller now sees a `Cgroup` or `JailRoot` residual carrying the errno of the failed examination, for example `EACCES` or `EIO`, and must retry instead of forgetting the jail.
- A launcher built before this change holds no lock, so its live leaves look unowned to a new build.
  A reclaim still cannot remove a leaf that holds a process, but `JailLedger::recover` would kill it, so recovery must not be pointed at the leaves of an older launcher that is still running.
- Leaves named `soma-prewarm-<random>` that a dead launcher left are not reclaimed by this rule, because no launch reuses their names.

## Upgrade and rollback

- A launcher built before this change takes no lock on its leaves, so to this build a leaf it holds looks like one nobody owns.
  This build will not remove such a leaf while it holds a process, but `JailLedger::recover` would kill what is in it.
- A launcher built before this change does not look for the lock either, so after a rollback it treats the leaves of a launcher of this build as it treated any leaf: by name alone.
- The operating rule: stop every launcher of the other build that shares the cgroup root, and let its machines end or be destroyed, before a launcher of this build is started there, and the same in the other direction for a rollback.
  The two builds must never launch under one cgroup root at the same time.
- Nothing on disk changes format, so no migration is needed once the older processes are gone.

## Evidence

The author of the change reported that the 62 library tests of `soma-jail` passed.
They include `a_leaf_a_live_owner_holds_is_never_reclaimed` and `a_stale_owner_cannot_kill_or_remove_a_successor_under_its_name`, which use ordinary directories in place of cgroup leaves.

The author of the later change reported that `a_leaf_whose_name_cannot_be_examined_is_kept_and_retried` passed; it makes the name fail with `ENOTDIR` on an ordinary directory.
No test starts launchers of two builds under one root.

The privileged live tests in `scripts/jail-live-tests.sh` were not run, so the lock, the reclaim and the recovery have not been confirmed on a real cgroup filesystem.
Nothing was run on KVM.
