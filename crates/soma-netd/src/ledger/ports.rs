//! The host ports one publishing assignment resolved.
//!
//! The assignment record holds the admitted intent, which for an automatic publication names
//! no port: the kernel chose it when the reservation was bound. The reservation is a socket of
//! the broker process and is gone when that process ends, while the translation it stood for
//! stays in the kernel. This record is what lets the next process bind the same endpoints
//! again and render the same mappings, so a published port is never translating without an
//! owner of its host endpoint.

use std::{fs, io};

use super::Ledger;
use crate::{BundleId, CleanupGeneration, Error, Step};

const MAGIC: &[u8; 8] = b"SOMANETP";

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
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                if self.ports(bundle, generation)?.as_deref() == Some(ports) {
                    Ok(())
                } else {
                    Err(Error::LedgerConflict)
                }
            }
            Err(error) => Err(Error::io(Step::LedgerWrite, &error)),
        }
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
        let bytes = match fs::read(self.path(bundle, generation, "ports")) {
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
}
