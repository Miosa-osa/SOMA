//! The host's master key file.

use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Read as _, Write as _};
use std::path::{Path, PathBuf};

use super::{KEY_LEN, KeyError, file_mode::owner_only, random};

const UNREADABLE: KeyError = KeyError::KeyFile("the host key could not be read");

/// Reads the master key of this host, which is never created here.
pub(super) fn read(path: &Path) -> Result<[u8; KEY_LEN], KeyError> {
    read_file(path).map_err(|_| UNREADABLE)
}

/// Reads the master key, creating it when this host does not have one yet.
pub(super) fn read_or_create(path: &Path) -> Result<[u8; KEY_LEN], KeyError> {
    let key = match read_file(path) {
        Err(error) if error.kind() == ErrorKind::NotFound => create(path)?,
        read => read.map_err(|_| UNREADABLE)?,
    };
    // Synced here and not only where it is created: a sync that failed there, or in another
    // process, leaves a key that reads well and whose name a crash can still take.
    if let Some(parent) = path.parent().filter(|it| !it.as_os_str().is_empty()) {
        sync_directory(parent).map_err(|_| KeyError::KeyFile("the host key's name"))?;
    }
    Ok(key)
}

/// Reads a master key file and refuses anything that is not exactly key-sized.
fn read_file(path: &Path) -> std::io::Result<[u8; KEY_LEN]> {
    let mut file = OpenOptions::new().read(true).open(path)?;
    let mut key = [0_u8; KEY_LEN];
    file.read_exact(&mut key)?;
    let mut extra = [0_u8; 1];
    if file.read(&mut extra)? != 0 {
        return Err(std::io::Error::new(
            ErrorKind::InvalidData,
            "the master key file is longer than a key",
        ));
    }
    Ok(key)
}

/// Creates the master key on first use, root-only, and never replaces one that exists.
///
/// The key gets its name only once it is whole on the disk, because a short file there would
/// refuse every later seal of this host.
pub(super) fn create(path: &Path) -> Result<[u8; KEY_LEN], KeyError> {
    let Some(parent) = path.parent() else {
        return Err(KeyError::KeyFile("the host key has no directory"));
    };
    fs::create_dir_all(parent).map_err(|_| KeyError::KeyFile("the host key directory"))?;
    let mut key = [0_u8; KEY_LEN];
    random(&mut key)?;
    let mut suffix = [0_u8; 16];
    random(&mut suffix)?;
    let mut name = path.as_os_str().to_owned();
    name.push(format!(".{:032x}.tmp", u128::from_be_bytes(suffix)));
    let staged = PathBuf::from(name);
    let linked = owner_only(OpenOptions::new().write(true).create_new(true))
        .open(&staged)
        .and_then(|mut file| {
            file.write_all(&key)?;
            file.sync_all()
        })
        .and_then(|()| fs::hard_link(&staged, path));
    let _ignored = fs::remove_file(&staged);
    match linked {
        Ok(()) => Ok(key),
        // Another process created it first, and its key is this host's.
        Err(error) if error.kind() == ErrorKind::AlreadyExists => read(path),
        Err(_) => Err(KeyError::KeyFile("the host key could not be created")),
    }
}

/// A directory cannot be opened to sync it on Windows, where no key is ever sealed.
#[cfg_attr(not(unix), allow(unused_variables, clippy::unnecessary_wraps))]
fn sync_directory(directory: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    fs::File::open(directory)?.sync_all()?;
    Ok(())
}
