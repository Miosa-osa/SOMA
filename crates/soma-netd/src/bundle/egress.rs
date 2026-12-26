//! Changing the egress of one activated bundle.
//!
//! A bundle's outbound policy lives in its sandbox ruleset, rendered from the admitted intent.
//! [`Broker::set_egress`] renders that ruleset again for another egress class and DNS state and
//! swaps it in one `nft` transaction, so there is no instant at which the table is missing or
//! half written.
//!
//! Closing is stricter than opening. The new ruleset no longer accepts established flows, so
//! they stop at once, but their conntrack entries would still be there to match a later reopen.
//! So a close also flushes the sandbox namespace's entries and the bundle's host zone. A close
//! that fails after the swap has already denied traffic and still reports the failure, and
//! asking again repeats the flushes: a close is never reported as done on a retry that skipped
//! them.

use std::time::Duration;

use soma_supervise::TERMINATION_GRACE;

use crate::{
    Assigned, Broker, BundleNames, ConntrackZone, EgressClass, Error, Lease, NetworkIntent,
    PublishedPort, SandboxRuleset, namespace::NetNamespace, nft,
};

use super::Recovered;

/// The longest [`Broker::set_egress`] takes.
///
/// A close runs three tools in turn, one to apply the ruleset and two to flush, and the first
/// that has to be ended at its deadline is the last to run.
pub(crate) const CHANGE_CEILING: Duration = nft::DEADLINE
    .saturating_mul(3)
    .saturating_add(TERMINATION_GRACE);

/// What one egress change did.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EgressChange {
    /// The egress class now in force.
    pub egress: EgressClass,
    /// Whether DNS is now permitted.
    pub dns: bool,
    /// Whether the ruleset differs from before the call.
    pub changed: bool,
}

/// What one bundle's sandbox ruleset is rendered from and applied to, whoever assigned it.
struct Rules<'a> {
    names: &'a BundleNames,
    namespace: &'a NetNamespace,
    lease: Lease,
    guest_mac: [u8; 6],
    zone: ConntrackZone,
    published: &'a [PublishedPort],
}

impl Broker {
    /// Sets the egress class and DNS state of an activated assignment.
    ///
    /// Idempotent: asking for the state already in force answers `changed: false` without
    /// touching the kernel, except that closing always re-applies and re-flushes.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidState`] for a bundle that is not activated, [`Error::InvalidIntent`]
    /// for DNS without egress, [`Error::InvalidState`] when DNS is asked for but the profile names
    /// no resolver, and the first kernel or tool failure otherwise. After a failed open the
    /// previous ruleset is still in force; after a failed close the ruleset already denies.
    pub fn set_egress(
        &self,
        assigned: &mut Assigned,
        egress: EgressClass,
        dns: bool,
    ) -> Result<EgressChange, Error> {
        if !assigned.active {
            return Err(Error::InvalidState("egress before activation"));
        }
        let bundle = &assigned.bundle;
        let rules = Rules {
            names: &bundle.names,
            namespace: &bundle.namespace,
            lease: bundle.leases.guest,
            guest_mac: bundle.macs.guest,
            zone: bundle.zone,
            published: &assigned.published,
        };
        self.change(&rules, &mut assigned.current, true, egress, dns)
    }

    /// Sets the egress class and DNS state of a bundle a previous process activated.
    ///
    /// `current` is what this process knows to be in force, or the recorded base when it has
    /// changed nothing yet. `known` says which: rules a previous process may have left are
    /// always replaced, so an unknown state is never answered as the one asked for.
    ///
    /// # Errors
    ///
    /// As [`Broker::set_egress`].
    pub(crate) fn set_recovered_egress(
        &self,
        bundle: &Recovered,
        current: &mut NetworkIntent,
        known: bool,
        egress: EgressClass,
        dns: bool,
    ) -> Result<EgressChange, Error> {
        let rules = Rules {
            names: &bundle.names,
            namespace: &bundle.namespace,
            lease: bundle.lease,
            guest_mac: bundle.guest_mac,
            zone: bundle.zone,
            published: &bundle.published,
        };
        self.change(&rules, current, known, egress, dns)
    }

    fn change(
        &self,
        rules: &Rules<'_>,
        current: &mut NetworkIntent,
        known: bool,
        egress: EgressClass,
        dns: bool,
    ) -> Result<EgressChange, Error> {
        let resolvers = if dns {
            let resolvers = self.profile.resolvers().to_vec();
            if resolvers.is_empty() {
                return Err(Error::InvalidState("no resolver to allow"));
            }
            resolvers
        } else {
            Vec::new()
        };
        let next = current.with_egress(egress, resolvers)?;
        let closing = !next.egress().forwards();
        let changed = next != *current;
        if known && !changed && !closing {
            return Ok(EgressChange {
                egress,
                dns,
                changed: false,
            });
        }
        let ruleset = SandboxRuleset {
            names: rules.names,
            lease: rules.lease,
            guest_mac: rules.guest_mac,
            intent: &next,
            protected: self.profile.protected(),
            published: rules.published,
            connect_ports: self.connect_ports.ranges(),
        }
        .render();
        rules.namespace.within(move || nft::apply(&ruleset))?;
        *current = next;
        if closing {
            let guest = rules.lease.guest();
            rules
                .namespace
                .within(move || nft::flush_opened_by(guest))?;
            nft::flush_zone(rules.zone)?;
        }
        Ok(EgressChange {
            egress,
            dns,
            changed,
        })
    }
}
