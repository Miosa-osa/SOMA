//! Why the store refused, and what of that says the sealed state itself is damaged.

use super::super::HeaderError;
use super::super::seal::SealError;
use crate::volume::keyring::KeyError;

#[derive(Debug)]
pub enum StoreError {
    Io(std::io::Error),
    Key(KeyError),
    /// The sealed members are damaged, or one is not there. A member that could not be read or written is `Io`.
    Seal(SealError),
    Header(HeaderError),
    /// The Suspension expired; it has been destroyed and cannot be resumed.
    Expired,
    /// No Suspension of that id exists here: it has no header.
    Missing,
}

impl From<std::io::Error> for StoreError {
    fn from(error: std::io::Error) -> Self {
        // Never `Missing`: a path that is not there says nothing of whether the Suspension is.
        Self::Io(error)
    }
}

impl From<SealError> for StoreError {
    fn from(error: SealError) -> Self {
        // Only what is left as `Seal` destroys a Suspension, so an I/O error never may be one.
        match error {
            SealError::Io(error) => Self::Io(error),
            damage => Self::Seal(damage),
        }
    }
}
