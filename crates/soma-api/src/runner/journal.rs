use std::{
    fs::OpenOptions,
    io,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::{SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};

/// The most entries that may wait for the writer.
///
/// The queue only grows while the disk refuses writes, and an entry is a few hundred bytes, so
/// this is tens of megabytes: enough for minutes of a full disk at a busy runner's rate, and a
/// bound on what such a disk can cost this process in memory. Past it an entry is dropped and
/// counted, which loses that line of usage instead of the process and every line with it.
///
/// The bound is a count kept beside an unbounded channel, not the capacity of a bounded one: a
/// bounded channel sets aside every slot when it is made, which would cost the whole bound for
/// the life of the process instead of only while the disk refuses writes.
const MAX_QUEUED_ENTRIES: usize = 1 << 18;

mod preparation;
mod refusal;
mod size;
mod writer;

pub use preparation::LaunchPreparation;
pub use refusal::RefusalKind;
pub use size::Size;

/// What one journal line records (contract C4).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryKind {
    Create,
    Exec,
    Destroy,
    /// A sandbox the runner's own sweep ended; `reason` says why.
    Expire,
    /// The runner paused, resumed or resized a sandbox. They are written only for a control plane
    /// that says it knows them, because one that does not would refuse the batch they are in.
    Pause,
    Resume,
    Resize,
}

/// Why the runner's sweep ended a sandbox (contract C7), carried as `reason` on `expire` lines.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExpireReason {
    Timeout,
    Suspended,
    SomaDisabled,
}

/// One served request, as the runner knows it when the response leaves.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub kind: EntryKind,
    pub tenant_id: String,
    pub key_id: Option<String>,
    pub project_id: Option<String>,
    pub sandbox_id: Option<String>,
    pub status: u16,
    pub ms: u64,
    pub exit_code: Option<i32>,
    pub cpu_ms: Option<u64>,
    pub lifetime_ms: Option<u64>,
    /// Present on `expire` lines only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<ExpireReason>,
    /// Which path the launch took, on `create` lines the engine reported it for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch: Option<LaunchPreparation>,
    /// Which refusal this was, on `create` lines that refused before launching. Both answer the
    /// same status, so this is the only thing that tells them apart.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refusal: Option<RefusalKind>,
    /// The disk space the sandbox holds for its own writes, on `pause` lines that could read it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held_disk_bytes: Option<u64>,
    /// The size asked for, on `create` lines that got as far as a launch, and the size it then
    /// has, on `pause`, `resume` and `resize` lines that could read it.
    #[serde(flatten)]
    pub size: Option<Size>,
}

/// One journal line in contract field order.
#[derive(Serialize)]
struct Line<'a> {
    runner: &'a str,
    boot_epoch: &'a str,
    offset: u64,
    ts: String,
    #[serde(flatten)]
    entry: &'a Entry,
}

#[derive(Deserialize)]
pub(crate) struct OffsetOnly {
    pub(crate) offset: u64,
}

/// The append-only paperwork journal of one runner process.
///
/// Every process start is a new boot epoch with its own file,
/// `<runner>.<boot_epoch>.ndjson`, whose offsets start at 1. The idempotency key is
/// `(runner, boot_epoch, offset)`, so a restart can never collide with lines already acked,
/// and nothing has to be recovered from the previous file before serving. Earlier epochs stay
/// on disk until the shipper has delivered them.
///
/// Entries are queued without blocking and written by one thread, one write per batch, synced
/// on an interval.
#[derive(Clone)]
pub struct Journal {
    sender: mpsc::Sender<Entry>,
    shared: Arc<Shared>,
}

struct Shared {
    directory: PathBuf,
    path: PathBuf,
    runner: String,
    epoch: String,
    /// The highest offset handed to the operating system.
    written: AtomicU64,
    /// Entries queued and not yet taken by the writer.
    queued: AtomicUsize,
    /// Entries dropped because the queue was full, since the writer last reported them.
    dropped: AtomicU64,
    appended: tokio::sync::Notify,
}

impl Journal {
    /// Starts a new boot epoch file in `directory` and its writer thread.
    ///
    /// # Errors
    ///
    /// Returns the failure to create the directory or the file, or a refusal when the
    /// directory is on a memory-backed filesystem that would lose the journal on reboot.
    pub fn open(directory: &Path, runner: &str) -> io::Result<Self> {
        std::fs::create_dir_all(directory)?;
        refuse_volatile(directory)?;
        let epoch = boot_epoch();
        let path = directory.join(format!("{runner}.{epoch}.ndjson"));
        let file = OpenOptions::new()
            .create_new(true)
            .append(true)
            .open(&path)?;
        let shared = Arc::new(Shared {
            directory: directory.to_owned(),
            path,
            runner: runner.to_owned(),
            epoch,
            written: AtomicU64::new(0),
            queued: AtomicUsize::new(0),
            dropped: AtomicU64::new(0),
            appended: tokio::sync::Notify::new(),
        });
        let (sender, receiver) = mpsc::channel();
        let writer = Arc::clone(&shared);
        thread::Builder::new()
            .name("soma-runner-journal".to_owned())
            .spawn(move || writer::write_loop(&writer, file, &receiver))?;
        Ok(Self { sender, shared })
    }

    /// Queues one entry. It never blocks the caller.
    pub fn record(&self, entry: Entry) {
        // A place in the queue is taken before the entry is sent and given back by the writer as
        // it takes the entry, so the count never reads lower than what the channel holds.
        let queued = &self.shared.queued;
        if queued.fetch_add(1, Ordering::AcqRel) >= MAX_QUEUED_ENTRIES {
            queued.fetch_sub(1, Ordering::AcqRel);
            self.shared.dropped.fetch_add(1, Ordering::AcqRel);
            return;
        }
        // The writer thread only stops when every sender is gone, so this does not fail while
        // the handle exists; if it ever did, the entry is counted as dropped like any other.
        if self.sender.send(entry).is_err() {
            queued.fetch_sub(1, Ordering::AcqRel);
            self.shared.dropped.fetch_add(1, Ordering::AcqRel);
        }
    }

    /// The highest offset of this epoch that the operating system has.
    #[must_use]
    pub fn written_offset(&self) -> u64 {
        self.shared.written.load(Ordering::Acquire)
    }

    /// Waits until the writer publishes a new written offset.
    pub async fn appended(&self) {
        self.shared.appended.notified().await;
    }

    /// This epoch's file.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.shared.path
    }

    #[must_use]
    pub fn directory(&self) -> &Path {
        &self.shared.directory
    }

    #[must_use]
    pub fn runner(&self) -> &str {
        &self.shared.runner
    }

    #[must_use]
    pub fn epoch(&self) -> &str {
        &self.shared.epoch
    }
}

/// A new boot epoch: milliseconds since 1970, zero padded so epochs sort by start time, plus
/// random bits so two starts in one millisecond still differ.
fn boot_epoch() -> String {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let random = uuid::Uuid::new_v4().simple().to_string();
    format!("{millis:013}-{}", &random[..8])
}

pub(crate) fn corrupt(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("journal: {message}"))
}

/// Refuses a journal directory on tmpfs or ramfs, where a reboot would lose unshipped usage.
#[cfg(target_os = "linux")]
fn refuse_volatile(directory: &Path) -> io::Result<()> {
    let directory = std::fs::canonicalize(directory)?;
    let mounts = std::fs::read_to_string("/proc/self/mounts")?;
    let filesystem = mounts
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let _device = fields.next()?;
            Some((PathBuf::from(fields.next()?), fields.next()?.to_owned()))
        })
        .filter(|(mount, _)| directory.starts_with(mount))
        .max_by_key(|(mount, _)| mount.components().count())
        .map(|(_, filesystem)| filesystem);
    match filesystem.as_deref() {
        Some("tmpfs" | "ramfs") => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the runner journal must be on persistent disk, not tmpfs",
        )),
        _ => Ok(()),
    }
}

#[cfg(not(target_os = "linux"))]
#[expect(
    clippy::unnecessary_wraps,
    reason = "matches the Linux check, which can refuse"
)]
const fn refuse_volatile(_directory: &Path) -> io::Result<()> {
    Ok(())
}

#[cfg(test)]
#[path = "journal_tests.rs"]
pub(crate) mod tests;
