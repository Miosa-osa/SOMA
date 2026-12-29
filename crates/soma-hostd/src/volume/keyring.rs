//! The per-volume data key of ADR 0053 Step A: generated at create, sealed under the host key,
//! removed with the volume.
//!
//! No volume data is encrypted with this key today, so removing it erases nothing and proves
//! nothing about the data. What protects a volume at rest is the host's encrypted data mount, and
//! what ends one is that its file is unlinked there. Only the suspension store, which uses the
//! same sealing, encrypts data under its keys (ADR 0034).
//!
//! The master key is a root-only file on the encrypted mount and never leaves it: it is created
//! `0600` on first use, and a host where it cannot be created or read refuses the volume rather
//! than writing a key down somewhere else.
//!
//! The sealed key sits beside the volume's write-ahead records, under the durable record root and
//! never in the volume directory, so destroying a volume has two things to remove rather than one.

use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write as _};
use std::path::{Path, PathBuf};

use chacha20poly1305::{
    ChaCha20Poly1305, Nonce,
    aead::{Aead as _, KeyInit as _},
};
use zeroize::Zeroize as _;

use crate::VolumeId;

mod error;
mod file_mode;
mod master;
pub use error::KeyError;

use file_mode::owner_only;

/// The environment variable naming the host's master key file.
pub const KEY_FILE_ENV: &str = "SOMA_HOSTD_VOLUME_KEY_FILE";
/// The master key file the reference Step A host carries, on its encrypted data mount.
pub const DEFAULT_KEY_FILE: &str = "/srv/miosa-enc/soma/volume-master.key";
/// The master key's length, in bytes.
pub const KEY_LEN: usize = 32;
/// The nonce length of the cipher this seals with, in bytes.
pub const NONCE_LEN: usize = 12;
/// The sealed data key's length: the key plus its authentication tag.
pub const SEALED_LEN: usize = KEY_LEN + 16;
/// The subtree of the record root holding one sealed key per volume.
pub const KEYS_DIR: &str = "keys";
/// The file one volume's sealed key is written to, under its own key directory.
pub const SEALED_FILE: &str = "dek";

/// One volume's data key, sealed and identified.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SealedKey {
    /// The identity the sidecar carries, derived from the sealed bytes.
    pub dek_id: [u8; 16],
    /// The nonce the sealed key was produced with, which belongs with the ciphertext.
    pub nonce: [u8; NONCE_LEN],
    /// The sealed key itself. Never written to a volume directory and never sent anywhere.
    pub sealed: [u8; SEALED_LEN],
}

/// The per-volume key operations a store performs.
///
/// It is a seam because the real one reads a root-only file on a host's encrypted mount, while a
/// test needs a deterministic answer and no key material on disk.
pub trait VolumeKeys {
    /// Generates a volume's data key and seals it under the host key.
    ///
    /// # Errors
    ///
    /// Returns [`KeyError`] when the host key cannot be read or created, or when the operating
    /// system refuses to produce random bytes.
    fn seal(&self, volume: VolumeId) -> Result<SealedKey, KeyError>;

    /// Writes one sealed key where a later start can unseal it.
    ///
    /// # Errors
    ///
    /// Returns [`KeyError`] when the record directory or the file cannot be written.
    fn record(&self, volume: VolumeId, key: &SealedKey) -> Result<(), KeyError>;

    /// Reads back one volume's sealed key.
    ///
    /// # Errors
    ///
    /// Returns [`KeyError::Missing`] when no sealed key exists for this volume.
    fn read(&self, volume: VolumeId) -> Result<SealedKey, KeyError>;

    /// Unseals one data key under the host key.
    ///
    /// # Errors
    ///
    /// Returns [`KeyError::Seal`] when the frame is not the one this host sealed.
    fn unseal(&self, key: &SealedKey) -> Result<[u8; KEY_LEN], KeyError>;

    /// Removes one sealed key. It erases only what was encrypted under that key: a Suspension,
    /// and nothing of a volume.
    ///
    /// # Errors
    ///
    /// Returns [`KeyError`] when the sealed key exists and cannot be removed.
    fn destroy(&self, volume: VolumeId) -> Result<(), KeyError>;
}

/// The host's own keyring: a master key file on the encrypted mount, and one sealed key per volume
/// under the durable record root.
pub struct HostKeyring {
    master: PathBuf,
    /// Where this host kept its key before, for the keys sealed then. Nothing is sealed under one.
    earlier: Vec<PathBuf>,
    records: PathBuf,
}

impl HostKeyring {
    /// The keyring this host is configured with.
    #[must_use]
    pub fn from_env(records: &Path) -> Self {
        let master = std::env::var(KEY_FILE_ENV)
            .ok()
            .filter(|value| !value.trim().is_empty())
            .map_or_else(|| PathBuf::from(DEFAULT_KEY_FILE), PathBuf::from);
        Self::at(master, records)
    }

    /// The keyring reading `master` and recording under `records`.
    #[must_use]
    pub fn at(master: impl Into<PathBuf>, records: &Path) -> Self {
        Self {
            master: master.into(),
            earlier: Vec::new(),
            records: records.to_path_buf(),
        }
    }

    /// Opens also what was sealed under the keys at `earlier`, none of which is ever created.
    #[must_use]
    pub fn reading_also(mut self, earlier: Vec<PathBuf>) -> Self {
        self.earlier = earlier;
        self
    }

    /// The file one volume's sealed key is recorded in.
    ///
    /// It is a subtree of the record root rather than the volume's own record directory: the
    /// write-ahead records are one append-only family whose names are sequence numbers, and a
    /// key file among them would be counted as a record by every reader of that family.
    #[must_use]
    pub fn sealed_path(&self, volume: VolumeId) -> PathBuf {
        self.records
            .join(KEYS_DIR)
            .join(volume.hex())
            .join(SEALED_FILE)
    }

    /// Checks that a data key could be sealed now, creating the master key on first use.
    ///
    /// # Errors
    ///
    /// Returns [`KeyError`] when the master key cannot be read or created.
    pub fn ready(&self) -> Result<(), KeyError> {
        self.sealing_key().map(drop)
    }

    /// The master key to seal under, created `0600` when this host does not have one yet.
    fn sealing_key(&self) -> Result<[u8; KEY_LEN], KeyError> {
        master::read_or_create(&self.master)
    }
}

/// Fills `bytes` from the operating system.
fn random(bytes: &mut [u8]) -> Result<(), KeyError> {
    getrandom::getrandom(bytes).map_err(|_| KeyError::Random)
}

/// The identity of one sealed key: a digest of the sealed bytes, so two volumes sealed under the
/// same master key are still distinguishable and a shortened frame cannot pass as another.
fn dek_id(sealed: &[u8]) -> [u8; 16] {
    use sha2::{Digest as _, Sha256};
    let digest = Sha256::digest(sealed);
    let mut id = [0_u8; 16];
    id.copy_from_slice(&digest[..16]);
    id
}

/// Opens one data key under the master key at `master`.
///
/// That key is never created here: a new one opens nothing, and would stand where the missing one
/// belongs.
fn unseal_under(master: &Path, key: &SealedKey) -> Result<[u8; KEY_LEN], KeyError> {
    let master = master::read(master)?;
    let cipher = ChaCha20Poly1305::new((&master).into());
    let opened = cipher
        .decrypt(&Nonce::from(key.nonce), key.sealed.as_slice())
        .map_err(|_| KeyError::Seal)?;
    if opened.len() != KEY_LEN {
        return Err(KeyError::Seal);
    }
    let mut dek = [0_u8; KEY_LEN];
    dek.copy_from_slice(&opened);
    Ok(dek)
}

impl VolumeKeys for HostKeyring {
    fn seal(&self, _volume: VolumeId) -> Result<SealedKey, KeyError> {
        let master = self.sealing_key()?;
        let mut dek = [0_u8; KEY_LEN];
        random(&mut dek)?;
        let mut nonce = [0_u8; NONCE_LEN];
        random(&mut nonce)?;
        let cipher = ChaCha20Poly1305::new((&master).into());
        let sealed = cipher
            .encrypt(&Nonce::from(nonce), dek.as_slice())
            .map_err(|_| KeyError::Seal)?;
        if sealed.len() != SEALED_LEN {
            return Err(KeyError::Seal);
        }
        let mut bytes = [0_u8; SEALED_LEN];
        bytes.copy_from_slice(&sealed);
        let id = dek_id(&bytes);
        dek.zeroize();
        Ok(SealedKey {
            dek_id: id,
            nonce,
            sealed: bytes,
        })
    }

    fn record(&self, volume: VolumeId, key: &SealedKey) -> Result<(), KeyError> {
        let path = self.sealed_path(volume);
        let Some(parent) = path.parent() else {
            return Err(KeyError::Record("the sealed key has no directory"));
        };
        fs::create_dir_all(parent).map_err(|_| KeyError::Record("sealed key directory"))?;
        let mut body = Vec::with_capacity(NONCE_LEN + SEALED_LEN);
        body.extend_from_slice(&key.nonce);
        body.extend_from_slice(&key.sealed);
        // The file is replaced whole: a sealed key is one fixed-size frame, and writing over it
        // is how a re-record after a lost answer stays a single key rather than two.
        let mut file = owner_only(OpenOptions::new().write(true).create(true).truncate(true))
            .open(&path)
            .map_err(|_| KeyError::Record("sealed key file"))?;
        file.write_all(&body)
            .map_err(|_| KeyError::Record("sealed key write"))?;
        file.sync_all()
            .map_err(|_| KeyError::Record("sealed key sync"))
    }

    fn read(&self, volume: VolumeId) -> Result<SealedKey, KeyError> {
        let path = self.sealed_path(volume);
        let body = fs::read(&path).map_err(|error| {
            if error.kind() == ErrorKind::NotFound {
                KeyError::Missing
            } else {
                KeyError::Record("sealed key read")
            }
        })?;
        if body.len() != NONCE_LEN + SEALED_LEN {
            return Err(KeyError::Record("the sealed key file is not one"));
        }
        let mut nonce = [0_u8; NONCE_LEN];
        nonce.copy_from_slice(&body[..NONCE_LEN]);
        let mut sealed = [0_u8; SEALED_LEN];
        sealed.copy_from_slice(&body[NONCE_LEN..]);
        Ok(SealedKey {
            dek_id: dek_id(&sealed),
            nonce,
            sealed,
        })
    }

    fn unseal(&self, key: &SealedKey) -> Result<[u8; KEY_LEN], KeyError> {
        // The seal is authenticated, so only the key it was made under opens it.
        unseal_under(&self.master, key).or_else(|error| {
            self.earlier
                .iter()
                .find_map(|master| unseal_under(master, key).ok())
                .ok_or(error)
        })
    }

    fn destroy(&self, volume: VolumeId) -> Result<(), KeyError> {
        let path = self.sealed_path(volume);
        match fs::remove_file(&path) {
            // A key that is already gone is the state destroy wanted, so a replay after a lost
            // answer succeeds rather than reporting a volume whose key nobody holds.
            Err(error) if error.kind() != ErrorKind::NotFound => {
                return Err(KeyError::Record("sealed key unlink"));
            }
            _ => {}
        }
        if let Some(directory) = path.parent() {
            let _ignored = fs::remove_dir(directory);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
