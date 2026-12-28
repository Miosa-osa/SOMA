//! A periodic per-bundle egress snapshot for the control plane's usage metering.
//!
//! Off unless `SOMA_NETD_USAGE_SNAPSHOT` names a file. While it is set the daemon reads, every
//! `SOMA_NETD_USAGE_SNAPSHOT_SECS` (default 30, at least 5), the sandbox veth counters of each
//! assigned and unreleased bundle (see [`crate::usage`]: the counters sit behind the forwarding
//! chain's drops, so they are the bytes the guest sent to where policy allows) and replaces the
//! file atomically. The counters live in the kernel with the bundle, so they keep counting across
//! a daemon restart; a reader tells a replaced bundle from a continuing one by its `bundle` id.
//!
//! A reader adds up differences, so a bundle must not drop out of the file while it lives and
//! its last bytes must be written once it is gone:
//!
//! - A snapshot the ledger could not be read for is not written; the previous file stays, and
//!   its `sampled_at_unix_ms` says how old it is.
//! - A bundle whose counters could not be read this time is written with the last counters that
//!   were, marked `"stale":true`. One never read is left out: nothing was reported for it yet.
//! - A released bundle is written with the counters read just before its teardown, marked
//!   `"released":true`, in every snapshot for [`RELEASED_RETENTION`] and in at least one. Those
//!   entries come first, so a reader that keeps one entry for an Instance keeps the live bundle.
//!   Once written as released a bundle is never written as live or stale again, however long the
//!   ledger goes on listing it: a release that was not complete keeps its record.
//!
//! The file is read-only evidence for a reader on the same host. Nothing here decides or changes
//! traffic. What was released is this process's memory: a daemon restart loses the final
//! counters it had not yet written for [`RELEASED_RETENTION`].

use std::{
    collections::BTreeMap,
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
    sync::{Mutex, PoisonError},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use crate::{AssignmentRecord, Broker, BundleNames, Usage, namespace::NetNamespace, usage};

mod released;

use released::Released;

const PATH_ENV: &str = "SOMA_NETD_USAGE_SNAPSHOT";
const SECS_ENV: &str = "SOMA_NETD_USAGE_SNAPSHOT_SECS";
const DEFAULT_SECS: u64 = 30;
const MIN_SECS: u64 = 5;

/// How long a released bundle's final counters stay in the snapshot.
pub(crate) const RELEASED_RETENTION: Duration = Duration::from_mins(5);

/// The final counters of released bundles, until the snapshot has carried them long enough.
static RELEASED: Mutex<Released> = Mutex::new(Released::off());

/// Where and how often to write the snapshot.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Config {
    path: PathBuf,
    interval: Duration,
}

impl Config {
    /// Reads the configuration from the environment; `None` leaves the snapshot off.
    pub(crate) fn from_env() -> Option<Self> {
        Self::parse(
            std::env::var(PATH_ENV).ok().as_deref(),
            std::env::var(SECS_ENV).ok().as_deref(),
        )
    }

    fn parse(path: Option<&str>, secs: Option<&str>) -> Option<Self> {
        let path = path.map(str::trim).filter(|path| !path.is_empty())?;
        let secs = secs
            .and_then(|secs| secs.trim().parse::<u64>().ok())
            .map_or(DEFAULT_SECS, |secs| secs.max(MIN_SECS));
        Some(Self {
            path: PathBuf::from(path),
            interval: Duration::from_secs(secs),
        })
    }
}

/// How one entry's counters were come by.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Reading {
    /// Read from the kernel for this snapshot.
    Live,
    /// The last counters read, because this snapshot's read failed.
    Stale,
    /// Read just before the bundle's teardown.
    Released,
}

/// One bundle's counters at one instant.
#[derive(Clone, Debug, Eq, PartialEq)]
struct Sample {
    instance: String,
    bundle: String,
    bytes_out: u64,
    packets_out: u64,
    reading: Reading,
}

impl Sample {
    fn of(named: &Named, counted: Usage, reading: Reading) -> Self {
        Self {
            instance: named.instance.clone(),
            bundle: named.bundle.clone(),
            bytes_out: counted.bytes_out,
            packets_out: counted.packets_out,
            reading,
        }
    }
}

/// The two names a snapshot gives a bundle: its Instance, and its own short form.
#[derive(Clone, Debug, Eq, PartialEq)]
struct Named {
    instance: String,
    bundle: String,
}

impl Named {
    fn of(record: &AssignmentRecord) -> Self {
        Self {
            instance: hex(record.instance.as_bytes()),
            bundle: record.bundle.short_hex(),
        }
    }
}

/// Keeps the final counters of a bundle this daemon just released, for the next snapshots.
///
/// Nothing is kept while the snapshot is off.
pub(crate) fn note_released(record: &AssignmentRecord, counted: Usage) {
    RELEASED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(
            Sample::of(&Named::of(record), counted, Reading::Released),
            Instant::now(),
        );
}

/// Writes the snapshot every interval, until `pause` says the daemon is stopping.
///
/// `pause` waits out one interval and answers whether to carry on.
pub(crate) fn run(broker: &Broker, config: &Config, pause: &dyn Fn(Duration) -> bool) {
    RELEASED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .turn_on();
    let mut last = BTreeMap::new();
    while pause(config.interval) {
        let records = match broker.ledger().unreleased() {
            Ok(records) => records,
            Err(error) => {
                // An empty or partial list would read as every bundle gone. The file is left as
                // it was, and its own timestamp says so.
                eprintln!("soma-netd: usage snapshot skipped, the ledger was not read: {error}");
                continue;
            }
        };
        let read = records
            .iter()
            .map(|record| {
                let named = Named::of(record);
                let counted = NetNamespace::open(&broker.namespace_dir().join(&named.bundle))
                    .and_then(|namespace| {
                        usage::read(&namespace, &BundleNames::new(&named.bundle).sandbox_veth)
                    })
                    .ok();
                (named, counted)
            })
            .collect::<Vec<_>>();
        if let Err(error) = publish(&config.path, &RELEASED, &mut last, &read, Instant::now()) {
            eprintln!(
                "soma-netd: usage snapshot {} not written: {error}",
                config.path.display()
            );
        }
    }
}

/// Writes one snapshot; `released` gives nothing up for one that did not reach its file.
fn publish(
    path: &Path,
    released: &Mutex<Released>,
    last: &mut BTreeMap<String, Sample>,
    read: &[(Named, Option<Usage>)],
    now: Instant,
) -> std::io::Result<()> {
    let gone = released
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .due(now, RELEASED_RETENTION);
    let samples = assemble(last, read, gone);
    write(path, &render(&samples, now_millis()))?;
    released
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .written();
    Ok(())
}

/// Puts one snapshot together: the released bundles, then every unreleased one that has counters.
///
/// `last` holds what was last written for each bundle the ledger lists: the counters a failed
/// read is answered from, or the final counters of a bundle already written as released. A
/// released bundle is written from `gone` only, and never again as live or stale while the
/// ledger lists it: its record can outlive an incomplete release, and counters read around its
/// teardown would put older ones after its final ones.
fn assemble(
    last: &mut BTreeMap<String, Sample>,
    read: &[(Named, Option<Usage>)],
    gone: Vec<Sample>,
) -> Vec<Sample> {
    let mut known = BTreeMap::new();
    let mut samples = gone;
    let released = samples.len();
    for (named, counted) in read {
        let earlier = last.get(&named.bundle);
        let finished = samples[..released]
            .iter()
            .find(|gone| gone.bundle == named.bundle && gone.instance == named.instance)
            .or_else(|| earlier.filter(|earlier| earlier.reading == Reading::Released));
        if let Some(finished) = finished {
            known.insert(named.bundle.clone(), finished.clone());
            continue;
        }
        let sample = match (counted, earlier) {
            (Some(counted), _) => Sample::of(named, *counted, Reading::Live),
            (None, Some(earlier)) => Sample {
                reading: Reading::Stale,
                ..earlier.clone()
            },
            (None, None) => continue,
        };
        known.insert(named.bundle.clone(), sample.clone());
        samples.push(sample);
    }
    *last = known;
    samples
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut out, byte| {
        let _ = write!(out, "{byte:02x}");
        out
    })
}

fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|elapsed| u64::try_from(elapsed.as_millis()).ok())
        .unwrap_or(0)
}

/// The snapshot as JSON; every value is a number, `true`, or a lowercase hex string, so nothing
/// needs escaping.
fn render(samples: &[Sample], sampled_at_unix_ms: u64) -> String {
    let bundles = samples
        .iter()
        .map(|sample| {
            let mark = match sample.reading {
                Reading::Live => "",
                Reading::Stale => ",\"stale\":true",
                Reading::Released => ",\"released\":true",
            };
            format!(
                "{{\"instance\":\"{}\",\"bundle\":\"{}\",\"bytes_out\":{},\"packets_out\":{}{mark}}}",
                sample.instance, sample.bundle, sample.bytes_out, sample.packets_out
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    format!(
        "{{\"version\":1,\"sampled_at_unix_ms\":{sampled_at_unix_ms},\"bundles\":[{bundles}]}}\n"
    )
}

/// Replaces `path` with `text` so a reader sees the old file or the new one, never half of one.
fn write(path: &Path, text: &str) -> std::io::Result<()> {
    let staging = path.with_extension("tmp");
    fs::write(&staging, text)?;
    fs::rename(&staging, path)
}

#[cfg(test)]
mod tests;
