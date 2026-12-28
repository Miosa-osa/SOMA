//! A deterministic MCP result for enumerating managed sandboxes.

use serde::Serialize;
use soma::{MachineListing, SandboxEntry, UnreadableRecord};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ListResult {
    entries: Vec<SandboxEntry>,
    unreadable: Vec<UnreadableRecord>,
}

impl ListResult {
    #[must_use]
    pub const fn new(entries: Vec<SandboxEntry>) -> Self {
        Self {
            entries,
            unreadable: Vec::new(),
        }
    }

    /// Builds the result from a listing, with the records it could not read.
    #[must_use]
    pub fn from_listing(listing: MachineListing) -> Self {
        let (entries, unreadable) = listing.into_parts();
        Self {
            entries,
            unreadable,
        }
    }

    #[must_use]
    pub fn body(&self) -> ListBody<'_> {
        ListBody {
            count: self.entries.len(),
            sandboxes: self.entries.iter().map(EntryBody::from).collect(),
            unreadable: self
                .unreadable
                .iter()
                .map(|record| UnreadableBody {
                    instance_id: record.instance_id().as_str(),
                    reason: record.reason(),
                })
                .collect(),
        }
    }
}

#[derive(Serialize)]
pub struct ListBody<'a> {
    count: usize,
    sandboxes: Vec<EntryBody<'a>>,
    /// Records the store holds but could not read; omitted when there are none.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    unreadable: Vec<UnreadableBody<'a>>,
}

#[derive(Serialize)]
struct UnreadableBody<'a> {
    instance_id: &'a str,
    reason: &'static str,
}

#[derive(Serialize)]
struct EntryBody<'a> {
    instance_id: &'a str,
    phase: &'static str,
    backend: soma::BackendKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<&'a str>,
    liveness: &'static str,
}

impl<'a> From<&'a SandboxEntry> for EntryBody<'a> {
    fn from(entry: &'a SandboxEntry) -> Self {
        Self {
            instance_id: entry.instance_id().as_str(),
            phase: entry.phase().code(),
            backend: entry.backend(),
            name: entry.name().map(soma::MachineName::as_str),
            liveness: entry.liveness().code(),
        }
    }
}
