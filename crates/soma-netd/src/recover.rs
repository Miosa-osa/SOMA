//! Putting a bundle claimed with no egress back to that base after the broker restarted.
//!
//! The kernel keeps a bundle's sandbox ruleset across a broker restart, but the broker's record of
//! which window is open lives in memory and is gone. A window that was open at the restart would
//! stay open with nothing left to close it. So at start, before the control socket is bound,
//! every unreleased assignment whose recorded base intent denies egress is rendered back to that
//! base and its tracked flows are flushed. A bundle whose base allows egress is not touched: its
//! ruleset is what it was claimed with, and cutting it would take the internet from sandboxes that
//! were never meant to lose it.
//!
//! If the base cannot be rendered back, forwarding is switched off in that namespace instead. The
//! table is never deleted: a deleted table filters nothing, and forwarding is on.
//!
//! Published ports are recovered the same way. The translation of a published port stays in the
//! kernel, but the socket that reserved its host endpoint belonged to the previous process. The
//! host port each publication resolved is recorded beside the assignment, so a start binds every
//! endpoint again before it serves a claim, and the restored base admits the same mappings.

use std::collections::BTreeMap;

use crate::{
    AssignmentRecord, Broker, BundleId, BundleNames, CleanupGeneration, Error, PortReservation,
    PublishedPort, SandboxRuleset, ingress, namespace::NetNamespace, nft, sysctl,
};

/// What a start did with the bundles it found.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RestoreReport {
    /// Bundles whose base ruleset was rendered back and whose tracked flows were flushed.
    pub restored: Vec<String>,
    /// Bundles whose base could not be rendered back, so forwarding was switched off instead.
    pub forwarding_off: Vec<String>,
    /// Bundles that could be neither restored nor cut off. These need an operator.
    pub failed: Vec<String>,
}

/// Returns every unreleased bundle claimed with no egress to that base.
///
/// # Errors
///
/// Returns a ledger read failure; nothing is changed then.
pub fn restore_base_rulesets(broker: &Broker) -> Result<RestoreReport, Error> {
    let mut report = RestoreReport::default();
    for record in broker.ledger().unreleased()? {
        if record.intent.egress().forwards() {
            continue;
        }
        let short = record.bundle.short_hex();
        if !broker.namespace_dir().join(&short).exists() {
            // The namespace is gone, so there is no ruleset to restore; reconciliation reports
            // the entry as drifted.
            continue;
        }
        if restore_one(broker, &record).is_ok() {
            report.restored.push(short);
        } else if cut_forwarding(broker, &record).is_ok() {
            report.forwarding_off.push(short);
        } else {
            report.failed.push(short);
        }
    }
    Ok(report)
}

fn restore_one(broker: &Broker, record: &AssignmentRecord) -> Result<(), Error> {
    let short = record.bundle.short_hex();
    let names = BundleNames::new(&short);
    let lease = broker
        .profile()
        .leases()
        .lease(record.lease_index)
        .ok_or(Error::InvalidState("lease index"))?;
    // A record whose resolved ports are unknown renders without them: the base still denies
    // egress, which is what this restore is for.
    let published = resolved_ports(broker, record)
        .and_then(|ports| {
            let publications = record.intent.publications().iter().zip(ports);
            publications
                .map(|(publication, port)| ingress::mapping(publication, port, lease.guest()))
                .collect::<Result<Vec<PublishedPort>, Error>>()
        })
        .unwrap_or_default();
    let ruleset = SandboxRuleset {
        names: &names,
        lease,
        guest_mac: record.guest_mac,
        intent: &record.intent,
        protected: broker.profile().protected(),
        published: &published,
        connect_ports: broker.connect_ports().ranges(),
    }
    .render();
    let namespace = NetNamespace::open(&broker.namespace_dir().join(&short))?;
    namespace.within(move || nft::apply(&ruleset))?;
    namespace.within(nft::flush_all)?;
    nft::flush_zone(record.zone)
}

fn cut_forwarding(broker: &Broker, record: &AssignmentRecord) -> Result<(), Error> {
    NetNamespace::open(&broker.namespace_dir().join(record.bundle.short_hex()))?
        .within(|| sysctl::set_forwarding(false))
}

/// The host port each publication of `record` holds, in publication order.
///
/// A record written before resolved ports were recorded is still answered when every
/// publication named its port; one with an automatic port cannot be.
fn resolved_ports(broker: &Broker, record: &AssignmentRecord) -> Result<Vec<u16>, Error> {
    let publications = record.intent.publications();
    if let Some(ports) = broker.ledger().ports(record.bundle, record.generation)? {
        return if ports.len() == publications.len() {
            Ok(ports)
        } else {
            Err(Error::LedgerCorrupt)
        };
    }
    publications
        .iter()
        .map(|publication| {
            let requested = publication.host_port().requested();
            requested
                .map(u16::from)
                .ok_or(Error::InvalidState("published port not recorded"))
        })
        .collect()
}

/// The host endpoints a start took back, by the slot that owns them.
#[derive(Debug, Default)]
pub(crate) struct Rebound {
    /// The reservations of every assignment whose endpoints were all bound again.
    pub(crate) held: BTreeMap<(BundleId, CleanupGeneration), Vec<PortReservation>>,
    /// Bundles with a publication whose host endpoint could not be bound again.
    pub(crate) failed: Vec<String>,
}

/// Binds the host endpoint of every publication an unreleased assignment still translates.
///
/// # Errors
///
/// Returns a ledger read failure; nothing is bound then.
pub(crate) fn rebind_publications(broker: &Broker) -> Result<Rebound, Error> {
    let mut rebound = Rebound::default();
    for record in broker.ledger().unreleased()? {
        let publications = record.intent.publications();
        if publications.is_empty() {
            continue;
        }
        let held = resolved_ports(broker, &record).and_then(|ports| {
            let endpoints = publications.iter().zip(ports);
            endpoints
                .map(|(publication, port)| ingress::reserve_at(publication, port))
                .collect::<Result<Vec<PortReservation>, Error>>()
        });
        match held {
            Ok(held) => {
                rebound
                    .held
                    .insert((record.bundle, record.generation), held);
            }
            Err(_) => rebound.failed.push(record.bundle.short_hex()),
        }
    }
    Ok(rebound)
}

impl Broker {
    /// Reserves the host endpoint of every publication and records the ports it resolved, so a
    /// later process can own the same endpoints again.
    pub(crate) fn reserve_recorded(
        &self,
        slot: (BundleId, CleanupGeneration),
        intent: &crate::NetworkIntent,
    ) -> Result<Vec<PortReservation>, Error> {
        let reservations = ingress::reserve(intent.publications())?;
        if !reservations.is_empty() {
            let ports: Vec<u16> = reservations
                .iter()
                .map(PortReservation::host_port)
                .collect();
            self.ledger().record_ports(slot.0, slot.1, &ports)?;
        }
        Ok(reservations)
    }
}
