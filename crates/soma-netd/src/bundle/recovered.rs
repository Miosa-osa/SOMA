//! A bundle a previous broker process assigned and activated, as its ledger record names it.
//!
//! What a restart takes with it is the TAP descriptor, the port reservations and the activation
//! receipt. A dial and an egress change need none of them: the names, the MAC and the zone are in
//! the record, and the namespace is pinned and holds the address of the lease.
//!
//! Whether the bundle was activated is not in the record, and is read from the kernel instead.
//! Forwarding is off when a bundle is prepared and is switched on only by an activation whose
//! receipt authenticated, so a namespace that forwards belongs to an activated bundle. One a
//! start could only cut off no longer forwards, and is refused like one never activated.

use crate::{
    AssignmentRecord, Broker, BundleNames, ConntrackZone, Error, Lease, PublishedPort, Step,
    ingress, link, namespace::NetNamespace, sysctl,
};

/// One activated bundle this process did not assign.
#[derive(Debug)]
pub(crate) struct Recovered {
    pub(crate) names: BundleNames,
    pub(crate) namespace: NetNamespace,
    pub(crate) lease: Lease,
    pub(crate) guest_mac: [u8; 6],
    pub(crate) zone: ConntrackZone,
    pub(crate) published: Vec<PublishedPort>,
}

impl Broker {
    /// Finds the kernel state an unreleased `record` names.
    ///
    /// The caller has checked that the record is unreleased and that its peer owns it.
    ///
    /// A record written under another profile is served too. What was rendered or allocated from
    /// that profile and could name something else now, the lease, is read from the namespace.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidState`] for a bundle that does not forward, or the kernel failure
    /// of entering its namespace.
    pub(crate) fn recovered(&self, record: &AssignmentRecord) -> Result<Recovered, Error> {
        let short = record.bundle.short_hex();
        let names = BundleNames::new(&short);
        let namespace = NetNamespace::open(&self.ns_dir.join(&short))?;
        if !namespace.within(sysctl::forwarding)? {
            return Err(Error::InvalidState("bundle is not activated"));
        }
        let lease = self.lease_of(record, &names, &namespace)?;
        Ok(Recovered {
            names,
            namespace,
            lease,
            guest_mac: record.guest_mac,
            zone: record.zone,
            published: self.published_of(record, lease),
        })
    }

    /// The guest lease the bundle of `record` was given.
    ///
    /// The record holds its index alone, which names another address once the operator has
    /// changed the lease plan, so it is read from the TAP. A TAP that is gone went with its
    /// machine, and then no guest has an address and the index is as good.
    pub(crate) fn lease_of(
        &self,
        record: &AssignmentRecord,
        names: &BundleNames,
        namespace: &NetNamespace,
    ) -> Result<Lease, Error> {
        let index = record.lease_index;
        match namespace.within(|| link::address(&link::control_socket()?, &names.tap)) {
            Ok(gateway) => Lease::behind(gateway, index),
            Err(Error::Kernel {
                step: Step::GetAddress,
                errno: libc::ENODEV,
            }) => self.profile.leases().lease(index),
            Err(error) => return Err(error),
        }
        .ok_or(Error::InvalidProfile("lease"))
    }

    /// The mappings `record` published. One whose resolved ports are unknown has none here: a
    /// ruleset rendered from it still has the egress it was asked to have.
    pub(crate) fn published_of(
        &self,
        record: &AssignmentRecord,
        lease: Lease,
    ) -> Vec<PublishedPort> {
        (self.ledger.resolved_ports(record))
            .and_then(|ports| {
                let publications = record.intent.publications().iter().zip(ports);
                publications
                    .map(|(publication, port)| ingress::mapping(publication, port, lease.guest()))
                    .collect()
            })
            .unwrap_or_default()
    }
}
