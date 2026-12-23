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

The trust assumption is that every launcher that shares a cgroup root is a build that takes this lock.
The lock is advisory, so it does not restrain any other privileged process.

## Consequences

- An Instance whose launcher was killed can be launched again without an operator removing directories.
- A caller of `JailLedger::recover` during a handover between two daemons must treat the `EWOULDBLOCK` residual as "still owned", not as a failed cleanup.
  No crate in this repository calls it outside the jail's own live tests.
- A caller that depends on the order of residuals sees the jail root before the cgroup leaf.
- A launcher built before this change holds no lock, so its live leaves look unowned to a new build.
  A reclaim still cannot remove a leaf that holds a process, but `JailLedger::recover` would kill it, so recovery must not be pointed at the leaves of an older launcher that is still running.
- Leaves named `soma-prewarm-<random>` that a dead launcher left are not reclaimed by this rule, because no launch reuses their names.

## Evidence

The author of the change reported that the 62 library tests of `soma-jail` passed.
They include `a_leaf_a_live_owner_holds_is_never_reclaimed` and `a_stale_owner_cannot_kill_or_remove_a_successor_under_its_name`, which use ordinary directories in place of cgroup leaves.

The privileged live tests in `scripts/jail-live-tests.sh` were not run, so the lock, the reclaim and the recovery have not been confirmed on a real cgroup filesystem.
Nothing was run on KVM.
