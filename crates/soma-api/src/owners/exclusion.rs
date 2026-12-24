//! Keeps the record sweep and a launch of the same identity out of each other's way.
//!
//! A launch claims its owner before it writes its record, and the sweep forgets the owner of an
//! identity that has none. Interleaved, the sweep would forget the owner the launch had just
//! relied on and leave a running sandbox nobody but the platform can reach.
//!
//! The exclusion is held in this process's memory, and beside owner records that are files in a
//! [`Lock`] as well, because another service on the same state root sweeps the same records.

use std::{
    collections::HashMap,
    io,
    sync::{Condvar, LazyLock, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

use soma::InstanceId;

use super::{Owners, Resource, lock::Lock};

/// What holds each identity now.
static HELD: LazyLock<Mutex<HashMap<String, Holder>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static FREED: Condvar = Condvar::new();

#[derive(Clone, Copy)]
enum Holder {
    /// So many launches; the state store decides between them.
    Launches(usize),
    /// The release of a record, or a volume's one change: nothing else beside it.
    Release,
}

fn held() -> MutexGuard<'static, HashMap<String, Holder>> {
    HELD.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One hold on an identity, given back when dropped.
#[derive(Debug)]
pub struct Identity {
    key: String,
    lock: Option<Lock>,
}

impl Identity {
    const fn new(key: String) -> Self {
        Self { key, lock: None }
    }
}

/// Holds `instance` for a launch, after waiting for a release of its old record to finish, here or
/// in another service that keeps the same `owners`.
///
/// # Errors
///
/// Returns the error of a lock beside the owner records that could not be taken.
pub fn launching(owners: Option<&Owners>, instance: &InstanceId) -> io::Result<Identity> {
    let mut identity = launching_here(instance);
    if let Some(path) = owners.and_then(|kept| kept.lock(Resource::Sandbox, instance.as_str())) {
        identity.lock = Some(Lock::shared(&path)?);
    }
    Ok(identity)
}

fn launching_here(instance: &InstanceId) -> Identity {
    let key = instance.as_str().to_owned();
    let mut identities = held();
    loop {
        let launches = match identities.get(&key) {
            Some(Holder::Release) => {
                identities = FREED
                    .wait(identities)
                    .unwrap_or_else(PoisonError::into_inner);
                continue;
            }
            Some(Holder::Launches(launches)) => *launches,
            None => 0,
        };
        identities.insert(key.clone(), Holder::Launches(launches + 1));
        return Identity::new(key);
    }
}

/// Holds `instance` for the release of its record, or nothing while anything else holds it, here
/// or in another service that keeps the same `owners`.
///
/// Beside owner records that are files, a launch of an identity that shares its lock file counts as
/// a hold too, so a caller asks again later.
///
/// # Errors
///
/// Returns the error of a lock beside the owner records that could not be taken.
pub fn releasing(owners: Option<&Owners>, instance: &InstanceId) -> io::Result<Option<Identity>> {
    let key = instance.as_str().to_owned();
    let mut identities = held();
    if identities.contains_key(&key) {
        return Ok(None);
    }
    identities.insert(key.clone(), Holder::Release);
    drop(identities);
    let mut identity = Identity::new(key);
    if let Some(path) = owners.and_then(|kept| kept.lock(Resource::Sandbox, instance.as_str())) {
        let Some(alone) = Lock::try_alone(&path)? else {
            return Ok(None);
        };
        identity.lock = Some(alone);
    }
    Ok(Some(identity))
}

/// Holds `volume` alone, after waiting for whatever else holds it, here or in another service that
/// keeps the same `owners`, or nothing when that takes longer than `patience`.
///
/// An attach and a destroy each ask the host daemon and then write the volume's owner. Interleaved,
/// a destroy would forget the owner of a volume an attach had just created again.
/// The host daemon's answer can take as long as a filesystem tool does, which has no deadline, so
/// the wait for it has one: whoever waits keeps a connection and a pooled facade.
///
/// # Errors
///
/// Returns the error of a lock beside the owner records that could not be taken.
pub(crate) fn volume(
    owners: Option<&Owners>,
    volume: &str,
    patience: Duration,
) -> io::Result<Option<Identity>> {
    let asked = Instant::now();
    // Apart from every sandbox identity, which is hexadecimal alone.
    let key = format!("volume {}", volume.to_ascii_lowercase());
    let (mut identities, waited) = FREED
        .wait_timeout_while(held(), patience, |identities| identities.contains_key(&key))
        .unwrap_or_else(PoisonError::into_inner);
    if waited.timed_out() {
        return Ok(None);
    }
    identities.insert(key.clone(), Holder::Release);
    drop(identities);
    let mut identity = Identity::new(key);
    if let Some(path) = owners.and_then(|kept| kept.lock(Resource::Volume, volume)) {
        let Some(lock) = Lock::alone(&path, patience.saturating_sub(asked.elapsed()))? else {
            return Ok(None);
        };
        identity.lock = Some(lock);
    }
    Ok(Some(identity))
}

impl Drop for Identity {
    fn drop(&mut self) {
        // Before the memory of this process says that the identity is free.
        drop(self.lock.take());
        let mut identities = held();
        match identities.get(&self.key) {
            Some(Holder::Launches(launches)) if *launches > 1 => {
                let left = Holder::Launches(launches - 1);
                identities.insert(self.key.clone(), left);
            }
            _ => {
                identities.remove(&self.key);
            }
        }
        FREED.notify_all();
    }
}
