//! The records of paused sandboxes this host keeps beside its checkpoints (ADR 0120).

use std::{path::Path, sync::Once};

use soma::{InstanceId, StateStoreFailure, StateStoreFailureKind};

use super::{ROOT_VARIABLE, configured_root, retention, tenant};
use crate::file_store::{Checkpoints, KeptRecords};

/// Turns the keeping off, and hands back what is kept.
const SWITCH: &str = "SOMA_KEEP_PAUSED_RECORDS";
const MACHINE_ID: &str = "/etc/machine-id";

struct Published;

impl Checkpoints for Published {
    fn has(&self, instance: &InstanceId) -> Result<bool, StateStoreFailure> {
        retention::has_published(instance).map_err(|_| unavailable())
    }

    fn instances(&self) -> Result<Vec<InstanceId>, StateStoreFailure> {
        let root = configured_root().map_err(|_| unavailable())?;
        let kept = tenant::kept(&root).map_err(|_| unavailable())?;
        Ok(kept.into_iter().map(|(instance, _)| instance).collect())
    }
}

const fn unavailable() -> StateStoreFailure {
    StateStoreFailure::new(StateStoreFailureKind::Unavailable)
}

/// Where `state_root`, which exists, keeps the records of its paused sandboxes, on a host that
/// has a checkpoint store.
pub(crate) fn kept_records(state_root: &Path) -> Option<KeptRecords> {
    static REPORTED: Once = Once::new();
    let root = std::env::var_os(ROOT_VARIABLE)?;
    let keeps = switched_on(std::env::var(SWITCH).ok().as_deref());
    let kept = std::fs::read_to_string(MACHINE_ID).and_then(|machine| {
        KeptRecords::new(
            Path::new(&root),
            &machine,
            state_root,
            Box::new(Published),
            keeps,
        )
    });
    kept.inspect_err(|error| {
        REPORTED.call_once(|| {
            eprintln!("soma: the records of paused sandboxes are not kept over a reboot: {error}");
        });
    })
    .ok()
}

/// On unless it is turned off.
fn switched_on(value: Option<&str>) -> bool {
    !value.is_some_and(|value| {
        ["0", "off", "false"].contains(&value.trim().to_ascii_lowercase().as_str())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paused_records_are_kept_unless_the_operator_turns_it_off() {
        for on in [None, Some(""), Some("1"), Some("on")] {
            assert!(switched_on(on), "{on:?}");
        }
        for off in ["0", "off", "FALSE", " 0 "] {
            assert!(!switched_on(Some(off)), "{off:?}");
        }
    }
}
