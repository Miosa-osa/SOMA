use std::{
    io,
    sync::Arc,
    time::{Duration, Instant},
};

use bytes::Bytes;
use http_body_util::BodyExt;

use crate::runner::{
    control_plane::Client,
    feed::{FeedEvent, kind_of, seq_of},
    keys::{FeedViolation, KeyTable},
};

/// The control plane sends a heartbeat every 5 s; three missed ones end the connection.
const IDLE_LIMIT: Duration = Duration::from_secs(15);
const MIN_BACKOFF: Duration = Duration::from_millis(250);
const MAX_BACKOFF: Duration = Duration::from_secs(5);
/// No legitimate event is anywhere near this long; a line past it is a broken stream.
const MAX_LINE_BYTES: usize = 64 * 1024;
const FEED_PATH: &str = "/internal/soma-runner/feed";

/// Splits a growing byte buffer into complete feed lines and applies each to the table.
///
/// It is separate from the connection so the framing can be proved without a socket: chunk
/// boundaries from the network fall anywhere, including inside a line.
#[derive(Debug, Default)]
pub struct LineReader {
    buffer: Vec<u8>,
}

impl LineReader {
    /// Feeds one received chunk, applying every complete line it finishes.
    ///
    /// Returns how many events were applied.
    ///
    /// # Errors
    ///
    /// Returns an invalid-data error for a sequence that went backwards outside a snapshot, or a
    /// line longer than any real event. The caller reconnects from the last applied sequence. A
    /// malformed or refused event is skipped and logged instead, unless losing it may leave
    /// withdrawn access in force, which forces a full resync.
    pub fn push(&mut self, chunk: &[u8], table: &KeyTable, now: Instant) -> io::Result<usize> {
        self.buffer.extend_from_slice(chunk);
        let mut applied = 0;
        while let Some(end) = self.buffer.iter().position(|byte| *byte == b'\n') {
            let line: Vec<u8> = self.buffer.drain(..=end).collect();
            let Ok(line) = std::str::from_utf8(&line[..end]).map(str::trim) else {
                eprintln!("soma-api: runner feed: skipped a line that is not UTF-8");
                table.skip(None, now);
                table.owe_resync(now);
                pay_owed_resync(table, now)?;
                continue;
            };
            if line.is_empty() {
                continue;
            }
            // One malformed event is skipped and logged, never allowed to stop the whole feed:
            // a stream that ends on it would leave the table empty or stale for every key.
            let event = match FeedEvent::parse(line) {
                Ok(event) => event,
                // An event that takes access away fails closed when it cannot be read: what it
                // named may still be admitted, so the table resyncs from a full snapshot.
                Err(error) if narrows(kind_of(line).as_deref(), table) => {
                    return Err(resync(
                        table,
                        &format!("a malformed event: {error}: {line}"),
                    ));
                }
                // Anything else is skipped, and may still owe a resync, which is not forced for
                // every such line.
                Err(error) => {
                    eprintln!("soma-api: runner feed: skipped a malformed event: {error}: {line}");
                    table.skip(seq_of(line), now);
                    if owes_resync(kind_of(line).as_deref()) {
                        table.owe_resync(now);
                    }
                    pay_owed_resync(table, now)?;
                    continue;
                }
            };
            match table.apply(&event, now) {
                Ok(()) => applied += 1,
                Err(regressed @ FeedViolation::SequenceRegressed { .. }) => {
                    return Err(invalid(&format!("{regressed:?}")));
                }
                Err(violation) if narrows(kind_of(line).as_deref(), table) => {
                    return Err(resync(
                        table,
                        &format!("a refused event: {violation:?}: {line}"),
                    ));
                }
                Err(violation) => {
                    eprintln!(
                        "soma-api: runner feed: skipped an event the table refused: {violation:?}: {line}"
                    );
                    table.skip(Some(event.seq()), now);
                    if owes_resync(kind_of(line).as_deref()) {
                        table.owe_resync(now);
                    }
                }
            }
            pay_owed_resync(table, now)?;
        }
        if self.buffer.len() > MAX_LINE_BYTES {
            // The same line may meet every connection that asks from the last applied sequence,
            // and hide all that follows it. A full snapshot is the way past it.
            table.owe_resync(now);
            pay_owed_resync(table, now)?;
            return Err(invalid("a feed line exceeded the line limit"));
        }
        Ok(applied)
    }
}

/// Whether losing an event of this kind would leave the live table admitting what the control
/// plane has withdrawn.
///
/// A revoke always would. A tenant policy carries the tenant's suspension and its limits, and a
/// key upsert can narrow a key's projects or its rate, so losing either as a delta leaves the old
/// record in force. Inside a snapshot the same loss only leaves the key or tenant out of the
/// table being built, which refuses it, so there the event is skipped: a resync would meet the
/// same line again and never end.
fn narrows(kind: Option<&str>, table: &KeyTable) -> bool {
    match kind {
        Some("key_revoke") => true,
        Some("tenant_policy" | "key_upsert") => !table.in_snapshot(),
        _ => false,
    }
}

/// Whether a skipped line of this kind owes a full resync.
///
/// One that does not name its kind may have taken access away. One that opens or ends a snapshot
/// loses that snapshot: its data lands on the live table without removing anything, or never does.
fn owes_resync(kind: Option<&str>) -> bool {
    matches!(kind, None | Some("snapshot_begin" | "snapshot_end"))
}

/// Follows the feed for the life of the process, reconnecting with `after=<last seq>`.
pub fn spawn(client: Arc<Client>, table: Arc<KeyTable>) {
    tokio::spawn(async move {
        let mut backoff = MIN_BACKOFF;
        loop {
            match follow(&client, &table).await {
                // A connection that ended before the snapshot did costs another whole one, so it
                // does not count as progress.
                Ok(applied) if applied > 0 && !table.awaits_snapshot() => backoff = MIN_BACKOFF,
                Ok(_) => {}
                Err(error) => eprintln!("soma-api: runner feed: {error}"),
            }
            tokio::time::sleep(backoff).await;
            backoff = (backoff * 2).min(MAX_BACKOFF);
        }
    });
}

/// Holds one feed connection open until it ends, returning how many events it applied.
async fn follow(client: &Client, table: &KeyTable) -> io::Result<usize> {
    table.begin_connection();
    let mut sender = client.connect().await?;
    let path = format!("{FEED_PATH}?after={}", table.last_seq());
    let request = client.request(http::Method::GET, &path, None, Bytes::new())?;
    let response = Client::send(&mut sender, request).await?;
    if response.status() != http::StatusCode::OK {
        return Err(invalid(&format!(
            "the control plane answered {}",
            response.status()
        )));
    }
    let mut body = response.into_body();
    let mut reader = LineReader::default();
    let mut applied = 0;
    loop {
        let frame = tokio::time::timeout(IDLE_LIMIT, body.frame())
            .await
            .map_err(|_| invalid("no feed event within the idle limit"))?;
        match frame {
            None => return Ok(applied),
            Some(Err(error)) => return Err(io::Error::other(error)),
            Some(Ok(frame)) => {
                if let Ok(data) = frame.into_data() {
                    applied += reader.push(&data, table, Instant::now())?;
                }
            }
        }
    }
}

/// Forces the resync a lost line owes, once it is due (see [`KeyTable::take_owed_resync`]).
///
/// Asked after every line, so that a resync which had to wait needs no second bad line: the
/// control plane's heartbeats alone bring it about.
fn pay_owed_resync(table: &KeyTable, now: Instant) -> io::Result<()> {
    if table.take_owed_resync(now) {
        return Err(resync(table, "a line that could not be used was lost"));
    }
    Ok(())
}

/// Forces a full resync and ends the connection (see [`KeyTable::require_resync`]).
fn resync(table: &KeyTable, reason: &str) -> io::Error {
    eprintln!(
        "soma-api: runner feed: {reason}; resyncing from after=0, creates refused until the snapshot ends"
    );
    table.require_resync();
    invalid(reason)
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("feed: {message}"))
}
