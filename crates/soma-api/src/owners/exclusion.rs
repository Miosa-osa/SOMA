//! Keeps the record sweep and a launch of the same identity out of each other's way.
//!
//! A launch claims its owner before it writes its record, and the sweep releases an ended record
//! and then forgets its owner. Interleaved, the sweep would forget the owner the launch had just
//! relied on and leave a running sandbox nobody but the platform can reach. Both run in this one
//! process, so the exclusion is held in its memory.

use std::{
    collections::HashMap,
    sync::{Condvar, LazyLock, Mutex, MutexGuard, PoisonError},
};

use soma::InstanceId;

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
pub struct Identity(String);

/// Holds `instance` for a launch, after waiting for a release of its old record to finish.
#[must_use]
pub fn launching(instance: &InstanceId) -> Identity {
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
        return Identity(key);
    }
}

/// Holds `instance` for the release of its record, or nothing while anything else holds it.
#[must_use]
pub fn releasing(instance: &InstanceId) -> Option<Identity> {
    let key = instance.as_str().to_owned();
    let mut identities = held();
    if identities.contains_key(&key) {
        return None;
    }
    identities.insert(key.clone(), Holder::Release);
    Some(Identity(key))
}

/// Holds `volume` alone, after waiting for whatever else holds it.
///
/// An attach and a destroy each ask the host daemon and then write the volume's owner. Interleaved,
/// a destroy would forget the owner of a volume an attach had just created again.
#[must_use]
pub(crate) fn volume(volume: &str) -> Identity {
    // Apart from every sandbox identity, which is hexadecimal alone.
    let key = format!("volume {}", volume.to_ascii_lowercase());
    let mut identities = held();
    while identities.contains_key(&key) {
        identities = FREED
            .wait(identities)
            .unwrap_or_else(PoisonError::into_inner);
    }
    identities.insert(key.clone(), Holder::Release);
    Identity(key)
}

impl Drop for Identity {
    fn drop(&mut self) {
        let mut identities = held();
        match identities.get(&self.0) {
            Some(Holder::Launches(launches)) if *launches > 1 => {
                let left = Holder::Launches(launches - 1);
                identities.insert(self.0.clone(), left);
            }
            _ => {
                identities.remove(&self.0);
            }
        }
        FREED.notify_all();
    }
}
