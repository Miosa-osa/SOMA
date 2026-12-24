//! The suspension store (ADR 0034): sealed Suspensions, each under a per-Suspension data key that
//! is itself sealed under the host key.
//!
//! The host key belongs outside the store, so that a copy of the store does not hold what opens it.
//! Nothing here checks where either lies: the caller chooses both.
//!
//! A suspension stages its three plaintext members (`memory.raw`, `overlay.raw`,
//! `state.somasnap`, the snapshot codec's names) in a directory of its own; [`Store::seal`] seals
//! them into `<root>/<id>/`, writes the header last, and removes the plaintext. [`Store::open`]
//! decrypts a Suspension back into a staging directory for a resume, verifying every member
//! against the header, and refuses one that has expired. [`Store::destroy`] destroys the data
//! key, which is what a destruction means here, and then removes the members.
//!
//! The data keys use the volume keyring's sealing, under a records directory of the store's own,
//! so a Suspension's key and a volume's key never share a name.

use std::fs::{self, File};
use std::io::{BufReader, BufWriter, ErrorKind, Write as _};
use std::path::{Path, PathBuf};

use super::seal::{DataKey, seal_member};
use super::{Header, HeaderError, MEMBERS, Member};
use crate::VolumeId;
use crate::ids::SuspensionId;
use crate::volume::keyring::{HostKeyring, VolumeKeys as _};

mod error;
mod member;
pub use error::StoreError;
use member::{open_one, sealed_name, staged_name};

const HEADER_FILE: &str = "header";

/// One host's suspension store.
pub struct Store {
    root: PathBuf,
    keys: HostKeyring,
}

/// The keyring names a sealed key by a 16-byte identity; a Suspension's is its id.
fn key_name(id: SuspensionId) -> Result<VolumeId, StoreError> {
    VolumeId::new(*id.as_bytes()).map_err(|_| StoreError::Header(HeaderError::ZeroId("id")))
}

impl Store {
    /// A store at `root`, sealing data keys under the host key file `master`.
    #[must_use]
    pub fn new(root: impl Into<PathBuf>, master: impl Into<PathBuf>) -> Self {
        let root = root.into();
        let keys = HostKeyring::at(master, &root.join("records"));
        Self { root, keys }
    }

    /// Opens also the Suspensions sealed while the host key was at one of `earlier`.
    #[must_use]
    pub fn reading_also(mut self, earlier: Vec<PathBuf>) -> Self {
        self.keys = self.keys.reading_also(earlier);
        self
    }

    fn directory(&self, id: SuspensionId) -> PathBuf {
        self.root.join(id.hex())
    }

    /// Seals the members staged in `staged` into a new Suspension described by `header` (whose
    /// member records are filled in here), then removes the plaintext.
    ///
    /// # Errors
    ///
    /// Returns the first failure, and leaves the staged plaintext for the caller to discard. The
    /// partial directory and the data key are removed, unless every member was sealed and only
    /// the sync of its name failed: that Suspension stays, and [`Self::sync_names`] settles it.
    /// An identity that is already sealed here is refused with nothing changed. The caller sees to
    /// it that one identity is sealed by one caller at a time: what is left of an unfinished seal
    /// of it is removed first.
    pub fn seal(&self, staged: &Path, mut header: Header) -> Result<Header, StoreError> {
        header.validate().map_err(StoreError::Header)?;
        let id = header.id;
        fs::create_dir_all(&self.root)?;
        let directory = self.directory(id);
        // Sealing it again would replace the only key the one already here opens with.
        if directory.try_exists().map_err(StoreError::Io)? {
            return Err(StoreError::Io(ErrorKind::AlreadyExists.into()));
        }
        let partial = self.root.join(format!("{}.partial", id.hex()));
        // An earlier attempt that failed for want of a descriptor may not have removed it either.
        match fs::remove_dir_all(&partial) {
            Err(error) if error.kind() != ErrorKind::NotFound => return Err(error.into()),
            _ => fs::create_dir(&partial)?,
        }
        let published = self
            .seal_into(staged, &partial, &mut header)
            .and_then(|()| Ok(fs::rename(&partial, &directory)?));
        if let Err(error) = published {
            let _ignored = fs::remove_dir_all(&partial);
            let _ignored = key_name(id).map(|name| self.keys.destroy(name));
            return Err(error);
        }
        // The caller answers for the Instance it ended on this, so the name and the key must
        // outlive a crash before it is given.
        self.sync_names(id)?;
        for member in MEMBERS {
            let _ignored = fs::remove_file(staged.join(staged_name(member)));
        }
        Ok(header)
    }

    /// Checks that a Suspension could be sealed here, making the host key on first use.
    ///
    /// A seal comes after its machine has ended, so a caller asks this before it ends one.
    ///
    /// # Errors
    ///
    /// Returns the failure to create the store or to read or create its host key.
    pub fn ready(&self) -> Result<(), StoreError> {
        fs::create_dir_all(&self.root)?;
        self.keys.ready().map_err(StoreError::Key)
    }

    fn seal_into(
        &self,
        staged: &Path,
        partial: &Path,
        header: &mut Header,
    ) -> Result<(), StoreError> {
        let name = key_name(header.id)?;
        let sealed_key = self.keys.seal(name).map_err(StoreError::Key)?;
        self.keys
            .record(name, &sealed_key)
            .map_err(StoreError::Key)?;
        let key = DataKey::from_bytes(self.keys.unseal(&sealed_key).map_err(StoreError::Key)?);
        for (member, slot) in MEMBERS.iter().zip(&mut header.members) {
            let source = staged.join(staged_name(*member));
            let mut out = BufWriter::new(File::create(partial.join(sealed_name(*member)))?);
            *slot = match File::open(&source) {
                Ok(file) => seal_member(
                    &key,
                    header.id,
                    *member,
                    &mut BufReader::new(file),
                    &mut out,
                )?,
                // A Generation with no writable storage has no overlay member to stage.
                Err(error) if error.kind() == ErrorKind::NotFound && *member == Member::Overlay => {
                    seal_member(&key, header.id, *member, &mut std::io::empty(), &mut out)?
                }
                Err(error) => return Err(error.into()),
            };
            out.into_inner()
                .map_err(|error| StoreError::Io(error.into_error()))?
                .sync_all()?;
        }
        let bytes = header.encode().map_err(StoreError::Header)?;
        let mut file = File::create(partial.join(HEADER_FILE))?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        sync_directory(partial)
    }

    /// Makes a published Suspension's name, and every name its key is found by, durable.
    ///
    /// # Errors
    ///
    /// Returns the first directory that could not be synced; the Suspension is left as it is.
    pub fn sync_names(&self, id: SuspensionId) -> Result<(), StoreError> {
        self.naming(id)?
            .iter()
            .try_for_each(|it| sync_directory(it))
    }

    /// The directories that hold the names of a Suspension and of its key, innermost first.
    fn naming(&self, id: SuspensionId) -> Result<Vec<PathBuf>, StoreError> {
        let key = self.keys.sealed_path(key_name(id)?);
        let within = key.ancestors().skip(1);
        Ok(within
            .take_while(|directory| directory.starts_with(&self.root))
            .map(Path::to_path_buf)
            .collect())
    }

    /// Reads a Suspension's header.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError::Missing`] for an unknown id and a header error for a damaged one.
    pub fn header(&self, id: SuspensionId) -> Result<Header, StoreError> {
        let bytes = fs::read(self.directory(id).join(HEADER_FILE)).map_err(|error| {
            if error.kind() == ErrorKind::NotFound {
                StoreError::Missing
            } else {
                StoreError::Io(error)
            }
        })?;
        Header::decode(&bytes).map_err(StoreError::Header)
    }

    /// Decrypts a Suspension into `target` for a resume, after checking it has not expired.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError::Expired`] for an expired Suspension and [`StoreError::Seal`] for one
    /// whose members do not verify or are not all there, and destroys both. Every other failure, a full disk under
    /// `target` included, leaves the Suspension to be opened again. The caller discards whatever
    /// `target` holds.
    pub fn open(
        &self,
        id: SuspensionId,
        now_unix: u64,
        target: &Path,
    ) -> Result<Header, StoreError> {
        let header = self.header(id)?;
        if header.expired_at(now_unix) {
            self.destroy(id)?;
            return Err(StoreError::Expired);
        }
        let name = key_name(id)?;
        let sealed_key = self.keys.read(name).map_err(StoreError::Key)?;
        let key = DataKey::from_bytes(self.keys.unseal(&sealed_key).map_err(StoreError::Key)?);
        fs::create_dir_all(target)?;
        let directory = self.directory(id);
        for (member, record) in MEMBERS.iter().zip(&header.members) {
            if let Err(error) = open_one(&key, &header, (*member, record), &directory, target) {
                if matches!(error, StoreError::Seal(_)) {
                    let _ignored = self.destroy(id);
                }
                return Err(error);
            }
        }
        Ok(header)
    }

    /// Whether the data key of a Suspension is here. One without it is what an interrupted
    /// destruction left, because a Suspension is published only once its key is recorded.
    ///
    /// # Errors
    ///
    /// Returns the failure to look, which says nothing of the key.
    pub fn has_key(&self, id: SuspensionId) -> Result<bool, StoreError> {
        Ok(self.keys.sealed_path(key_name(id)?).try_exists()?)
    }

    /// Destroys a Suspension's data key, durably, and then removes its members. Destroying one
    /// already gone succeeds.
    ///
    /// The members go last, so until the key can no longer come back after a crash the header
    /// still names the tenant, whose repeat is admitted by it and settles the destruction.
    ///
    /// # Errors
    ///
    /// Returns the failure to remove the key or to sync that it is gone, with the members left as
    /// they are, or the failure to remove the members, which nothing opens any more.
    pub fn destroy(&self, id: SuspensionId) -> Result<(), StoreError> {
        self.keys.destroy(key_name(id)?).map_err(StoreError::Key)?;
        for directory in self.naming(id)? {
            match sync_directory(&directory) {
                // The key's own directory went with it, and a store that sealed nothing has none.
                Err(StoreError::Io(error)) if error.kind() == ErrorKind::NotFound => {}
                synced => synced?,
            }
        }
        match fs::remove_dir_all(self.directory(id)) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(StoreError::Io(error)),
        }
        // Members a crash brings back have no key, and the next sweep removes them.
        let _ignored = sync_directory(&self.root);
        Ok(())
    }
}

/// A directory is synced where it can be opened as a file; Windows refuses that, and no Suspension
/// is ever sealed there.
#[cfg_attr(not(unix), allow(unused_variables, clippy::unnecessary_wraps))]
fn sync_directory(directory: &Path) -> Result<(), StoreError> {
    #[cfg(unix)]
    File::open(directory)?.sync_all()?;
    Ok(())
}
