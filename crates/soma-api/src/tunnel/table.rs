//! The tunnels that are open: how many each sandbox, each tenant and the process hold.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use super::{Refused, TunnelPolicy};

/// Counts open tunnels per sandbox, per tenant and in total, and enforces the policy.
#[derive(Debug)]
pub struct TunnelTable {
    policy: TunnelPolicy,
    state: Mutex<TableState>,
}

/// Whom an open tunnel is counted for, besides the process.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
enum Holder {
    Sandbox(String),
    Tenant(String),
}

#[derive(Debug, Default)]
struct TableState {
    /// Only holders with an open tunnel have an entry.
    held: HashMap<Holder, usize>,
    total: usize,
}

impl TunnelTable {
    #[must_use]
    pub fn new(policy: TunnelPolicy) -> Arc<Self> {
        Arc::new(Self {
            policy,
            state: Mutex::new(TableState::default()),
        })
    }

    #[must_use]
    pub const fn policy(&self) -> &TunnelPolicy {
        &self.policy
    }

    /// Takes a place for one tunnel to `port` of `sandbox`, or says why not.
    ///
    /// `tenant` is whose request it is, and may hold three quarters of the process's places
    /// across its sandboxes, as it may of the workers. `None` is the platform, which acts for
    /// every tenant and has no share of its own.
    ///
    /// # Errors
    ///
    /// Returns [`Refused::PortNotAllowed`] for a port outside the policy and
    /// [`Refused::Limit`] when the sandbox, the tenant or the process is full.
    pub fn admit(
        self: &Arc<Self>,
        tenant: Option<&str>,
        sandbox: &str,
        port: u16,
    ) -> Result<TunnelSlot, Refused> {
        if !self.policy.permits(port) {
            return Err(Refused::PortNotAllowed);
        }
        let total = self.policy.total;
        let per_tenant = (total - total / 4).max(1);
        let limits = [
            Some((Holder::Sandbox(sandbox.to_owned()), self.policy.per_sandbox)),
            tenant.map(|tenant| (Holder::Tenant(tenant.to_owned()), per_tenant)),
        ];
        let mut state = self.lock();
        let full = |(holder, limit): &(Holder, usize)| state.held(holder) >= *limit;
        if state.total >= total || limits.iter().flatten().any(full) {
            return Err(Refused::Limit);
        }
        let holders: Vec<Holder> = limits.into_iter().flatten().map(|(it, _)| it).collect();
        for holder in &holders {
            *state.held.entry(holder.clone()).or_default() += 1;
        }
        state.total += 1;
        Ok(TunnelSlot {
            table: Arc::clone(self),
            holders,
        })
    }

    /// Tunnels `sandbox` holds now.
    #[must_use]
    pub fn open_for(&self, sandbox: &str) -> usize {
        self.lock().held(&Holder::Sandbox(sandbox.to_owned()))
    }

    fn lock(&self) -> MutexGuard<'_, TableState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl TableState {
    fn held(&self, holder: &Holder) -> usize {
        self.held.get(holder).copied().unwrap_or(0)
    }
}

/// One tunnel's place in the table; dropping it gives the place back.
#[derive(Debug)]
pub struct TunnelSlot {
    table: Arc<TunnelTable>,
    holders: Vec<Holder>,
}

impl Drop for TunnelSlot {
    fn drop(&mut self) {
        let mut state = self.table.lock();
        for holder in &self.holders {
            if let Some(held) = state.held.get_mut(holder) {
                *held = held.saturating_sub(1);
                if *held == 0 {
                    state.held.remove(holder);
                }
            }
        }
        state.total = state.total.saturating_sub(1);
    }
}

#[cfg(test)]
mod tests {
    use super::{Refused, TunnelPolicy, TunnelTable};

    #[test]
    fn a_table_refuses_a_port_outside_the_policy_before_counting_it() {
        let table = TunnelTable::new(TunnelPolicy::default());
        assert_eq!(
            table.admit(None, "a", 22).unwrap_err(),
            Refused::PortNotAllowed
        );
        assert_eq!(table.open_for("a"), 0);
    }

    #[test]
    fn a_table_holds_each_sandbox_and_the_process_to_their_limits() {
        let table = TunnelTable::new(TunnelPolicy {
            per_sandbox: 2,
            total: 3,
            ..TunnelPolicy::default()
        });
        let a1 = table.admit(None, "a", 9223).expect("first");
        let _a2 = table.admit(None, "a", 9224).expect("second");
        assert_eq!(table.admit(None, "a", 9223).unwrap_err(), Refused::Limit);
        let _b1 = table
            .admit(None, "b", 9223)
            .expect("another sandbox has its own count");
        assert_eq!(
            table.admit(None, "c", 9223).unwrap_err(),
            Refused::Limit,
            "the process is full"
        );
        drop(a1);
        assert_eq!(table.open_for("a"), 1);
        let _c1 = table
            .admit(None, "c", 9223)
            .expect("a freed place is reusable");
    }

    /// A tenant with enough sandboxes used to take every place of the process.
    #[test]
    fn one_tenant_leaves_a_quarter_of_the_places_to_the_others() {
        let table = TunnelTable::new(TunnelPolicy {
            per_sandbox: 1,
            total: 8,
            ..TunnelPolicy::default()
        });
        let mut held: Vec<_> = (0..6)
            .map(|n| table.admit(Some("one"), &format!("s-{n}"), 9223))
            .collect::<Result<_, _>>()
            .expect("three quarters");
        let refused = table.admit(Some("one"), "s-6", 9223);
        assert_eq!(refused.unwrap_err(), Refused::Limit);
        let _other = table.admit(Some("two"), "t-0", 9223).expect("a place left");
        let _platform = table.admit(None, "s-6", 9223).expect("it has no share");
        held.pop();
        let _again = table
            .admit(Some("one"), "s-7", 9223)
            .expect("a freed place");
    }

    #[test]
    fn a_dropped_slot_forgets_its_holders() {
        let table = TunnelTable::new(TunnelPolicy::default());
        drop(table.admit(Some("one"), "a", 9223).expect("slot"));
        assert!(table.lock().held.is_empty());
        assert_eq!(table.lock().total, 0);
    }
}
