//! The one thread that puts journal entries in the epoch's file.

use std::{
    fs::File,
    io::{self, Write},
    sync::{atomic::Ordering, mpsc},
    thread,
    time::{Duration, Instant, SystemTime},
};

use crate::runner::clock::rfc3339_millis;

use super::{Entry, Line, Shared};

/// How many queued entries one write covers at most.
const MAX_WRITE_BATCH: usize = 4_096;
/// How often the writer syncs what it has written. The sync is the writer's own business and
/// never sits between a request and its response (contract C4).
const SYNC_INTERVAL: Duration = Duration::from_secs(1);
const WRITE_RETRY: Duration = Duration::from_secs(1);

pub(super) fn write_loop(shared: &Shared, mut file: File, receiver: &mpsc::Receiver<Entry>) {
    let mut offset = 0_u64;
    // How long the file is when it holds exactly the batches written so far.
    let mut length = 0_u64;
    let mut last_sync = Instant::now();
    let mut unsynced = false;
    loop {
        let first = match receiver.recv_timeout(SYNC_INTERVAL) {
            Ok(entry) => Some(entry),
            Err(mpsc::RecvTimeoutError::Timeout) => None,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };
        let mut batch: Vec<Entry> = first.into_iter().collect();
        while !batch.is_empty() && batch.len() < MAX_WRITE_BATCH {
            match receiver.try_recv() {
                Ok(entry) => batch.push(entry),
                Err(_) => break,
            }
        }
        // These entries have left the queue, written or not: their places are free again.
        shared.queued.fetch_sub(batch.len(), Ordering::AcqRel);
        let dropped = shared.dropped.swap(0, Ordering::AcqRel);
        if dropped > 0 {
            eprintln!(
                "soma-api: runner journal dropped {dropped} entries: the disk refused writes for long enough to fill the queue"
            );
        }
        if !batch.is_empty() {
            let bytes = encode(shared, &batch, offset);
            // A journal that cannot be written is retried rather than dropped: these lines are
            // what usage and billing are built from, and the disk coming back is the common case.
            let mut torn = false;
            while let Err(error) = write_whole(&mut file, &bytes, length, torn) {
                eprintln!("soma-api: runner journal write failed, retrying: {error}");
                torn = true;
                thread::sleep(WRITE_RETRY);
            }
            length += bytes.len() as u64;
            offset += batch.len() as u64;
            unsynced = true;
            shared.written.store(offset, Ordering::Release);
            shared.appended.notify_one();
        }
        if unsynced && last_sync.elapsed() >= SYNC_INTERVAL {
            if let Err(error) = file.sync_data() {
                eprintln!("soma-api: runner journal sync failed: {error}");
            }
            last_sync = Instant::now();
            unsynced = false;
        }
    }
    let _synced = file.sync_data();
}

/// Appends one batch to a file that is `length` bytes long without it.
///
/// A write that failed may have put part of the batch in the file. `torn` says an earlier
/// attempt at this batch failed, and the file is then cut back to `length` first, so the batch
/// is in the file exactly once and never behind a fragment of itself: a line the shipper cannot
/// read would stop this epoch, and every later one, from shipping.
fn write_whole(file: &mut File, bytes: &[u8], length: u64, torn: bool) -> io::Result<()> {
    if torn {
        file.set_len(length)?;
    }
    file.write_all(bytes)
}

fn encode(shared: &Shared, batch: &[Entry], after: u64) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(batch.len() * 320);
    for (index, entry) in (1_u64..).zip(batch) {
        let line = Line {
            runner: &shared.runner,
            boot_epoch: &shared.epoch,
            offset: after + index,
            ts: rfc3339_millis(SystemTime::now()),
            entry,
        };
        // Every field is a plain string, number, or null, which always encodes.
        let _encoded = serde_json::to_writer(&mut bytes, &line);
        bytes.push(b'\n');
    }
    bytes
}
