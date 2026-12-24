//! The suspension store (ADR 0034): sealed Suspensions on the host's encrypted data mount, each
//! under a per-Suspension data key that is itself sealed under the host key.
//!
//! A suspension stages its three plaintext members (`memory.raw`, `overlay.raw`,
//! `state.somasnap`, the snapshot codec's names) in a directory of its own; [`Store::seal`] seals
//! them into `<root>/<id>/`, writes the header last, and removes the plaintext. [`Store::open`]
//! decrypts a Suspension back into a staging directory for a resume, verifying every member
//! against the header, and refuses one that has expired. [`Store::destroy`] removes the members
//! and destroys the data key, which is what a destruction means here: the key is gone.
//!
//! The data keys use the volume keyring's sealing, under a records directory of the store's own,
//! so a Suspension's key and a volume's key never share a name.

use std::fs::{self, File};
use std::io::{BufReader, BufWriter, ErrorKind, Write as _};
use std::path::{Path, PathBuf};

use super::seal::{DataKey, SealError, open_member, seal_member};
use super::{Header, HeaderError, MEMBERS, Member, MemberRecord};
use crate::VolumeId;
use crate::ids::SuspensionId;
use crate::volume::keyring::{HostKeyring, VolumeKeys as _};

mod error;
pub use error::StoreError;

const HEADER_FILE: &str = "header";

/// The plaintext file a member is staged as, which is the snapshot codec's own name for it.
const fn staged_name(member: Member) -> &'static str {
    match member {
        Member::Memory => "memory.raw",
        Member::Overlay => "overlay.raw",
        Member::State => "state.somasnap",
    }
}

const fn sealed_name(member: Member) -> &'static str {
    match member {
        Member::Memory => "memory.sealed",
        Member::Overlay => "overlay.sealed",
        Member::State => "state.sealed",
    }
}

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
    /// An identity that is already sealed here is refused with nothing changed.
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
        fs::create_dir(&partial)?;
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
        let key = self.keys.sealed_path(key_name(id)?);
        for directory in key.ancestors().skip(1) {
            sync_directory(directory)?;
            if directory == self.root {
                break;
            }
        }
        Ok(())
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

    /// Removes a Suspension and destroys its data key. Destroying one already gone succeeds.
    ///
    /// # Errors
    ///
    /// Returns the failure to remove the members or the key.
    pub fn destroy(&self, id: SuspensionId) -> Result<(), StoreError> {
        match fs::remove_dir_all(self.directory(id)) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(StoreError::Io(error)),
        }
        self.keys.destroy(key_name(id)?).map_err(StoreError::Key)
    }
}

/// Decrypts one member into `target`, or only verifies it when it is the empty overlay of a
/// Generation with no writable storage, which has nothing to stage.
fn open_one(
    key: &DataKey,
    header: &Header,
    (member, record): (Member, &MemberRecord),
    directory: &Path,
    target: &Path,
) -> Result<(), StoreError> {
    let sealed = File::open(directory.join(sealed_name(member))).map_err(|error| {
        // A Suspension is published with every member, so one that is not there was lost since.
        if error.kind() == ErrorKind::NotFound {
            StoreError::Seal(SealError::Truncated)
        } else {
            StoreError::Io(error)
        }
    })?;
    let mut sealed = BufReader::new(sealed);
    if member == Member::Overlay && record.bytes == 0 {
        return Ok(open_member(
            key,
            header.id,
            member,
            record,
            &mut sealed,
            &mut std::io::Cursor::new(Vec::new()),
        )?);
    }
    let mut out = BufWriter::new(File::create(target.join(staged_name(member)))?);
    open_member(key, header.id, member, record, &mut sealed, &mut out)?;
    let file = out
        .into_inner()
        .map_err(|error| StoreError::Io(error.into_error()))?;
    // A trailing run of zeros was skipped over, so the length is what makes it read back.
    file.set_len(record.bytes)?;
    file.sync_all()?;
    Ok(())
}

/// A directory is synced where it can be opened as a file; Windows refuses that, and no Suspension
/// is ever sealed there.
#[cfg_attr(not(unix), allow(unused_variables, clippy::unnecessary_wraps))]
fn sync_directory(directory: &Path) -> Result<(), StoreError> {
    #[cfg(unix)]
    File::open(directory)?.sync_all()?;
    Ok(())
}
