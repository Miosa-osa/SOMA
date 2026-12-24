//! The host ports one publishing assignment resolved.
//!
//! The assignment record holds the admitted intent, which for an automatic publication names
//! no port: the kernel chose it when the reservation was bound. The reservation is a socket of
//! the broker process and is gone when that process ends, while the translation it stood for
//! stays in the kernel. This record is what lets the next process bind the same endpoints
//! again and render the same mappings, so a published port is never translating without an
//! owner of its host endpoint.
//!
//! An assignment written before ports were recorded has no such record. A port one of its
//! publications named is the port it resolved, and a claim is answered from it. An automatic
//! port of such an assignment is not known here, and an assignment with one cannot be bound
//! again by a start.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    net::IpAddr,
    path::Path,
    sync::{Mutex, MutexGuard},
};

use soma::{HostBind, PortPublication};

use super::{AssignmentRecord, Ledger, read_record};
use crate::{BundleId, CleanupGeneration, Error, Step};

const MAGIC: &[u8; 8] = b"SOMANETP";

/// The ports every assignment holds, by record stem, kept in memory after one read of the
/// directory.
///
/// Sound for the reason the name index is: one process owns a ledger directory at a time. An
/// entry is added once its file exists and before the lock is given up, so the index never
/// misses a record this ledger wrote.
#[derive(Debug, Default)]
pub(super) struct Recorded(Mutex<Index>);

#[derive(Debug, Default)]
struct Index {
    /// `None` until the directory was read, and again when a write left it unknown.
    ports: Option<BTreeMap<String, Vec<u16>>>,
    /// The assignments this ledger wrote. One of them with no port record is a claim that has
    /// not reserved yet, or that failed before it could: nothing translates for it.
    here: BTreeSet<String>,
}

impl Recorded {
    fn lock(&self) -> MutexGuard<'_, Index> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Notes an assignment whose file this ledger just created.
    pub(super) fn created(&self, path: &Path) {
        if path.extension().is_some_and(|kind| kind == "assigned")
            && let Some(stem) = stem_of(path)
        {
            self.lock().here.insert(stem);
        }
    }

    /// Drops the ports of a record that was pruned.
    pub(super) fn removed(&self, stem: &str) {
        let mut index = self.lock();
        index.here.remove(stem);
        if let Some(recorded) = index.ports.as_mut() {
            recorded.remove(stem);
        }
    }
}

/// The host port each publication named, in publication order, and zero for one that left it
/// to the kernel. Zero is no port, so it is never the port a claim asks about.
fn named(publications: &[PortPublication]) -> Vec<u16> {
    let ports = publications.iter();
    ports
        .map(|publication| publication.host_port().requested().map_or(0, u16::from))
        .collect()
}

/// Whether a socket bound to one address stands in the way of one bound to the other, which is
/// also whether a translation for one matches traffic addressed to the other.
///
/// Addresses of one family meet when they are equal or either is the wildcard. An IPv6 socket
/// that is not IPv6-only takes IPv4 traffic too, so it is taken to meet every IPv4 address.
fn same_endpoint(left: HostBind, right: HostBind) -> bool {
    match (left.address(), right.address()) {
        (IpAddr::V4(left), IpAddr::V4(right)) => {
            left == right || left.is_unspecified() || right.is_unspecified()
        }
        (IpAddr::V6(left), IpAddr::V6(right)) => {
            left == right || left.is_unspecified() || right.is_unspecified()
        }
        _ => left.v6_only().or(right.v6_only()) != Some(true),
    }
}

impl Ledger {
    /// Records the host port of every publication of one assignment, in publication order.
    ///
    /// # Errors
    ///
    /// Returns [`Error::LedgerConflict`] when different ports are already recorded for the
    /// slot, or [`Error::Kernel`] at [`Step::LedgerWrite`].
    pub(crate) fn record_ports(
        &self,
        bundle: BundleId,
        generation: CleanupGeneration,
        ports: &[u16],
    ) -> Result<(), Error> {
        let mut bytes = MAGIC.to_vec();
        for port in ports {
            bytes.extend_from_slice(&port.to_be_bytes());
        }
        let path = self.path(bundle, generation, "ports");
        match self.publish(&path, &bytes) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                if self.ports(bundle, generation)?.as_deref() != Some(ports) {
                    return Err(Error::LedgerConflict);
                }
            }
            // The file may exist all the same: only making it durable failed.
            Err(error) => {
                self.recorded.lock().ports = None;
                return Err(Error::io(Step::LedgerWrite, &error));
            }
        }
        if let (Some(recorded), Some(stem)) = (self.recorded.lock().ports.as_mut(), stem_of(&path))
        {
            recorded.insert(stem, ports.to_vec());
        }
        Ok(())
    }

    /// Returns the recorded host ports of one assignment, or `None` when none were recorded.
    ///
    /// # Errors
    ///
    /// Returns [`Error::LedgerCorrupt`] for a record that is not a whole list of nonzero
    /// ports, or [`Error::Kernel`] at [`Step::LedgerRead`].
    pub(crate) fn ports(
        &self,
        bundle: BundleId,
        generation: CleanupGeneration,
    ) -> Result<Option<Vec<u16>>, Error> {
        read_ports(&self.path(bundle, generation, "ports"))
    }

    /// The host port each publication of `record` holds, in publication order.
    ///
    /// A record written before resolved ports were recorded is still answered when every
    /// publication named its port; one with an automatic port cannot be.
    ///
    /// # Errors
    ///
    /// Returns [`Error::LedgerCorrupt`] when the recorded ports are not one for each
    /// publication, [`Error::InvalidState`] when an automatic port was never recorded, or the
    /// failure of [`Ledger::ports`].
    pub(crate) fn resolved_ports(&self, record: &AssignmentRecord) -> Result<Vec<u16>, Error> {
        let publications = record.intent.publications();
        match self.ports(record.bundle, record.generation)? {
            Some(ports) if ports.len() == publications.len() => Ok(ports),
            Some(_) => Err(Error::LedgerCorrupt),
            None => Some(named(publications))
                .filter(|ports| !ports.contains(&0))
                .ok_or(Error::InvalidState("published port not recorded")),
        }
    }

    /// Whether an unreleased assignment other than `own` holds `port` for a publication that
    /// meets `publication`: its translation is in the kernel, whoever holds the host endpoint
    /// now.
    ///
    /// Two publications meet when they have one protocol and one port and their host addresses
    /// are equal or either is the wildcard, so a port published on one address is not refused
    /// to a publication on another. An assignment a previous process wrote without a port
    /// record is answered from the ports its publications named; an automatic port of such an
    /// assignment is not known and is never answered for.
    ///
    /// The directory is listed, and every unreleased assignment without a port record read, by
    /// the first call only.
    ///
    /// # Errors
    ///
    /// Returns [`Error::LedgerCorrupt`] or [`Error::Kernel`] at [`Step::LedgerRead`] when a
    /// record cannot be read, so the answer is not known.
    pub(crate) fn translates(
        &self,
        own: (BundleId, CleanupGeneration),
        publication: &PortPublication,
        port: u16,
    ) -> Result<bool, Error> {
        let own = stem_of(&self.path(own.0, own.1, "ports"));
        let mut index = self.recorded.lock();
        let Index { ports, here } = &mut *index;
        let recorded = match ports.as_mut() {
            Some(recorded) => recorded,
            None => ports.insert(read_all(&self.root, here)?),
        };
        for (stem, ports) in recorded.iter() {
            if !ports.contains(&port) || own.as_ref() == Some(stem) {
                continue;
            }
            // The release marker is tested before the assignment is read, as in `lookup`.
            if self.root.join(format!("{stem}.released")).exists() {
                continue;
            }
            let Some(record) = read_record(&self.root.join(format!("{stem}.assigned")))? else {
                continue;
            };
            let mut others = record.intent.publications().iter().zip(ports);
            if others.any(|(other, held)| {
                *held == port
                    && other.protocol() == publication.protocol()
                    && same_endpoint(other.bind(), publication.bind())
            }) {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

fn stem_of(path: &Path) -> Option<String> {
    path.file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
}

/// Reads the ports of every assignment in the directory that has any.
///
/// `here` names the assignments this ledger wrote, which have a port record or translate
/// nothing. Every other unreleased assignment without one was written before ports were
/// recorded, and holds each port a publication of it named.
fn read_all(root: &Path, here: &BTreeSet<String>) -> Result<BTreeMap<String, Vec<u16>>, Error> {
    let mut recorded = BTreeMap::new();
    let mut assigned = Vec::new();
    for entry in fs::read_dir(root).map_err(|error| Error::io(Step::LedgerRead, &error))? {
        let entry = entry.map_err(|error| Error::io(Step::LedgerRead, &error))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        // A name with a leading dot is a write that never became a record.
        if name.starts_with('.') {
            continue;
        }
        if let Some(stem) = name.strip_suffix(".ports") {
            // A record pruned between the listing and the read is simply no longer one.
            if let Some(ports) = read_ports(&entry.path())? {
                recorded.insert(stem.to_owned(), ports);
            }
        } else if let Some(stem) = name.strip_suffix(".assigned") {
            assigned.push(stem.to_owned());
        }
    }
    for stem in assigned {
        // The release marker is tested before the assignment is read, as in `lookup`.
        if recorded.contains_key(&stem)
            || here.contains(&stem)
            || root.join(format!("{stem}.released")).exists()
        {
            continue;
        }
        let record = read_record(&root.join(format!("{stem}.assigned")))?;
        let ports = record.map(|record| named(record.intent.publications()));
        if let Some(ports) = ports.filter(|ports| ports.iter().any(|port| *port != 0)) {
            recorded.insert(stem, ports);
        }
    }
    Ok(recorded)
}

fn read_ports(path: &Path) -> Result<Option<Vec<u16>>, Error> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(Error::io(Step::LedgerRead, &error)),
    };
    let body = bytes.strip_prefix(MAGIC).ok_or(Error::LedgerCorrupt)?;
    let (pairs, rest) = body.as_chunks::<2>();
    if !rest.is_empty() {
        return Err(Error::LedgerCorrupt);
    }
    pairs
        .iter()
        .map(|pair| match u16::from_be_bytes(*pair) {
            0 => Err(Error::LedgerCorrupt),
            port => Ok(port),
        })
        .collect::<Result<Vec<u16>, Error>>()
        .map(Some)
}

#[cfg(test)]
mod tests;
