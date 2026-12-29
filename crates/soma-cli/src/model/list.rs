//! What the envelope says about the set of sandboxes this state root holds.
//!
//! Two facts per sandbox, kept apart. `state` is what the durable record says its last completed
//! transition left it in; `host` is what the backend could still reach when the listing ran. A
//! record can say `active` while the process that held its machine is gone, so collapsing the two
//! into one word would report a dead sandbox as a usable one.

use serde::Serialize;
use soma::{BackendKind, InstanceId, MachineListing};

#[derive(Clone, Eq, PartialEq, Serialize)]
pub struct SandboxListEntry {
    pub instance_id: InstanceId,
    pub state: &'static str,
    pub host: &'static str,
    pub backend: BackendKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

#[derive(Clone, Eq, PartialEq, Serialize)]
pub struct SandboxListReport {
    pub sandboxes: Vec<SandboxListEntry>,
    pub count: usize,
    /// Records the store holds but could not read, named so that their absence from `sandboxes`
    /// is not taken for the absence of the sandboxes. Omitted when there are none.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unreadable: Vec<UnreadableListEntry>,
}

/// One record a listing could not read.
#[derive(Clone, Eq, PartialEq, Serialize)]
pub struct UnreadableListEntry {
    pub instance_id: InstanceId,
    pub reason: &'static str,
}

impl SandboxListReport {
    /// Builds the report from what the engine enumerated.
    #[must_use]
    pub fn new(listing: &MachineListing) -> Self {
        let sandboxes: Vec<SandboxListEntry> = listing
            .entries()
            .iter()
            .map(|entry| SandboxListEntry {
                instance_id: entry.instance_id().clone(),
                state: entry.phase().code(),
                host: entry.liveness().code(),
                backend: entry.backend(),
                name: entry.name().map(|name| name.as_str().to_owned()),
            })
            .collect();
        Self {
            count: sandboxes.len(),
            sandboxes,
            unreadable: listing
                .unreadable()
                .iter()
                .map(|record| UnreadableListEntry {
                    instance_id: record.instance_id().clone(),
                    reason: record.reason(),
                })
                .collect(),
        }
    }
}
