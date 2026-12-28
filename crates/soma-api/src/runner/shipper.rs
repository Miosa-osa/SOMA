use std::{io, path::PathBuf, sync::Arc, time::Duration};

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::client::conn::http1::SendRequest;
use serde::Deserialize;

use crate::runner::{
    control_plane::{Client, RESPONSE_TIMEOUT, within},
    journal::Journal,
    journal_reader::{AckFile, Reader, ShippedLine, epoch_files},
};

const JOURNAL_PATH: &str = "/internal/soma-runner/journal";
/// How long the shipper sleeps when there is nothing new, if no append wakes it first.
const IDLE_POLL: Duration = Duration::from_secs(1);
const MIN_BACKOFF: Duration = Duration::from_millis(250);
const MAX_BACKOFF: Duration = Duration::from_secs(10);
const MAX_ACK_BYTES: usize = 4_096;

#[derive(Deserialize)]
struct Ack {
    acked: u64,
}

/// Where the reader goes after the control plane acknowledges a batch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Resume {
    /// The whole batch is stored; keep reading from where the batch ended.
    Continue,
    /// Part of the batch is stored; resend from this byte position.
    SeekTo(u64),
    /// The acknowledgement falls outside the batch; find `acked + 1` from the start.
    Rescan,
}

/// Decides how shipping resumes after `acked` comes back for `batch`.
#[must_use]
pub fn resume(batch: &[ShippedLine], acked: u64) -> Resume {
    let (Some(first), Some(last)) = (batch.first(), batch.last()) else {
        return Resume::Rescan;
    };
    if acked == last.offset {
        return Resume::Continue;
    }
    if acked + 1 < first.offset || acked > last.offset {
        return Resume::Rescan;
    }
    batch
        .iter()
        .find(|line| line.offset == acked + 1)
        .map_or(Resume::Rescan, |line| Resume::SeekTo(line.position))
}

/// Whether an acknowledgement shows that the control plane stored none of `batch`.
///
/// A `200` that stores nothing is not progress: the same lines are due again at once, and a
/// control plane that keeps answering so (one that drops the lines, for instance because they
/// name a runner its certificate check does not expect) would otherwise be posted the same batch
/// in a loop with no pause. The shipper treats it as a failed delivery and backs off.
///
/// The same holds after a journal line that carried an offset was skipped as unreadable: the
/// control plane acknowledges the offset before the gap, every batch from then on starts past
/// it, and each is a stalled one. Those lines stay unshipped, with the shipper backing off and
/// saying so, until the gap is dealt with by hand; the protocol has no way to declare one.
#[must_use]
pub fn stalled(batch: &[ShippedLine], acked: u64) -> bool {
    batch.first().is_some_and(|first| acked < first.offset)
}

/// Ships the journal to the control plane for the life of the process.
///
/// Earlier boot epochs ship before the current one, oldest first by name. Each batch holds lines of one epoch and is posted as NDJSON;
/// the control plane answers with the highest contiguous offset it stored for that epoch, which
/// is persisted beside the epoch's file so a restarted shipper resumes from `acked + 1`
/// (contract C4). An earlier epoch that is fully delivered is deleted. Ingest is idempotent on
/// `(runner, boot_epoch, offset)`, so a resend after a lost answer costs nothing but the bytes.
pub fn spawn(client: Arc<Client>, journal: Journal, batch_lines: usize) {
    tokio::spawn(async move {
        let mut shipper = Shipper {
            client,
            journal,
            batch_lines,
            target: None,
            sender: None,
        };
        shipper.run().await;
    });
}

struct Shipper {
    client: Arc<Client>,
    journal: Journal,
    batch_lines: usize,
    target: Option<Target>,
    sender: Option<SendRequest<Full<Bytes>>>,
}

/// The epoch file being shipped, with its reader and acknowledgement.
struct Target {
    epoch: String,
    path: PathBuf,
    acks: AckFile,
    acked: u64,
    reader: Reader,
}

impl Target {
    fn open(epoch: String, path: PathBuf) -> io::Result<Self> {
        let acks = AckFile::beside(&path);
        let acked = acks.load()?;
        let reader = Reader::after(&path, acked)?;
        Ok(Self {
            epoch,
            path,
            acks,
            acked,
            reader,
        })
    }

    /// Moves the reader to what is due after `stored` came back for `batch`.
    /// The answer of the last time leaves the same lines due. They are read again from where that
    /// read began, skipped lines included, instead of scanning the whole journal at every retry.
    fn follow(&mut self, batch: &[ShippedLine], stored: u64) -> io::Result<()> {
        if stalled(batch, stored) && stored == self.acked {
            self.reader.rewind();
        } else {
            match resume(batch, stored) {
                Resume::Continue => {}
                Resume::SeekTo(position) => self.reader.seek_to(position),
                Resume::Rescan => self.reader.seek_after(stored)?,
            }
        }
        Ok(())
    }
}

/// Where the shipper reads: the epoch, its file, and how far its lines are written.
struct Source {
    directory: PathBuf,
    runner: String,
    current_epoch: String,
    written: u64,
    batch_lines: usize,
}

/// Finds the next batch to ship, deleting earlier epochs once delivered.
///
/// The epoch being written is the last one opened, whatever its name says: epochs are named by the
/// clock, and one that was set back names this boot before the ones that came first.
fn next_batch(
    mut target: Option<Target>,
    source: &Source,
) -> io::Result<(Option<Target>, Vec<ShippedLine>)> {
    loop {
        let mut current = match target.take() {
            Some(current) => current,
            None => match epoch_files(&source.directory, &source.runner)?
                .into_iter()
                .min_by_key(|(epoch, _)| *epoch == source.current_epoch)
            {
                Some((epoch, path)) => Target::open(epoch, path)?,
                None => return Ok((None, Vec::new())),
            },
        };
        let live = current.epoch == source.current_epoch;
        let written = if live { source.written } else { u64::MAX };
        let batch = current.reader.batch(source.batch_lines, written)?;
        if !batch.is_empty() || live {
            return Ok((Some(current), batch));
        }
        // An earlier epoch with nothing left past its acknowledgement is delivered.
        std::fs::remove_file(&current.path)?;
        match std::fs::remove_file(current.acks.path()) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
    }
}

impl Shipper {
    async fn run(&mut self) {
        let mut backoff = MIN_BACKOFF;
        loop {
            match self.ship_batch().await {
                Ok(true) => backoff = MIN_BACKOFF,
                Ok(false) => {
                    let _woken = tokio::time::timeout(IDLE_POLL, self.journal.appended()).await;
                }
                Err(error) => {
                    eprintln!("soma-api: runner shipper: {error}");
                    self.sender = None;
                    tokio::time::sleep(backoff).await;
                    backoff = (backoff * 2).min(MAX_BACKOFF);
                }
            }
        }
    }

    /// Ships one batch; returns whether there was anything to ship.
    async fn ship_batch(&mut self) -> io::Result<bool> {
        let source = Source {
            directory: self.journal.directory().to_owned(),
            runner: self.journal.runner().to_owned(),
            current_epoch: self.journal.epoch().to_owned(),
            written: self.journal.written_offset(),
            batch_lines: self.batch_lines,
        };
        let target = self.target.take();
        let (target, batch) = blocking(move || next_batch(target, &source)).await?;
        self.target = target;
        if batch.is_empty() {
            return Ok(false);
        }
        let stored = match self.post(&batch).await {
            Ok(stored) => stored,
            Err(error) => {
                // Resend this same batch next time without rescanning the journal.
                if let (Some(target), Some(first)) = (self.target.as_mut(), batch.first()) {
                    target.reader.seek_to(first.position);
                }
                return Err(error);
            }
        };
        let Some(target) = self.target.as_mut() else {
            return Ok(true);
        };
        target.follow(&batch, stored)?;
        if stored != target.acked {
            target.acks.store(stored)?;
            target.acked = stored;
        }
        if stalled(&batch, stored) {
            let first = batch.first().map_or(0, |line| line.offset);
            return Err(io::Error::other(format!(
                "the control plane acknowledged {stored} for a batch of {} lines from offset \
                 {first} of epoch {}: it stored none of them; check that the journal's runner \
                 name `{}` is the one the control plane expects for this host's certificate, \
                 and whether an unreadable line was skipped before offset {first}, which leaves \
                 a gap the control plane waits on",
                batch.len(),
                target.epoch,
                self.journal.runner(),
            )));
        }
        Ok(true)
    }

    async fn post(&mut self, batch: &[ShippedLine]) -> io::Result<u64> {
        let mut body = Vec::with_capacity(batch.iter().map(|line| line.bytes.len()).sum());
        for line in batch {
            body.extend_from_slice(&line.bytes);
        }
        let request = self.client.request(
            http::Method::POST,
            JOURNAL_PATH,
            Some("application/x-ndjson"),
            Bytes::from(body),
        )?;
        let sender = match self.sender.as_mut() {
            Some(sender) if !sender.is_closed() => sender,
            _ => self.sender.insert(self.client.connect().await?),
        };
        let response = Client::send(sender, request).await?;
        let status = response.status();
        let acknowledgement = http_body_util::Limited::new(response.into_body(), MAX_ACK_BYTES);
        let bytes = within(RESPONSE_TIMEOUT, "reading an acknowledgement", async {
            acknowledgement.collect().await.map_err(io::Error::other)
        })
        .await?
        .to_bytes();
        if status != http::StatusCode::OK {
            // The answer's own words, so a refusal that names what it expected reaches the log.
            let said: String = String::from_utf8_lossy(&bytes)
                .chars()
                .filter(|character| character.is_ascii_graphic() || *character == ' ')
                .take(200)
                .collect();
            return Err(io::Error::other(format!(
                "the control plane answered {status}: {said}"
            )));
        }
        let ack: Ack = serde_json::from_slice(&bytes)
            .map_err(|_| io::Error::other("the acknowledgement is not {\"acked\":N}"))?;
        Ok(ack.acked)
    }
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> io::Result<T> + Send + 'static,
) -> io::Result<T> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(io::Error::other)?
}

#[cfg(test)]
#[path = "shipper_tests.rs"]
mod tests;
