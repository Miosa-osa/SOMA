use std::{path::Path, sync::Arc};

use super::{Resume, Shipper, Source, Target, next_batch, resume, stalled};
use crate::runner::{
    config::ControlPlaneConfig,
    control_plane::Client,
    journal::{
        Journal,
        tests::{entry, scratch, wait_for},
    },
    journal_reader::{AckFile, ShippedLine, epoch_files},
    tls::CertificateStore,
};

fn batch(offsets: std::ops::RangeInclusive<u64>) -> Vec<ShippedLine> {
    offsets
        .map(|offset| ShippedLine {
            offset,
            position: offset * 100,
            bytes: Vec::new(),
        })
        .collect()
}

#[test]
fn a_whole_acknowledgement_continues() {
    assert_eq!(resume(&batch(5..=9), 9), Resume::Continue);
}

#[test]
fn a_partial_acknowledgement_resends_from_the_next_offset() {
    assert_eq!(resume(&batch(5..=9), 6), Resume::SeekTo(700));
    assert_eq!(resume(&batch(5..=9), 4), Resume::SeekTo(500));
}

#[test]
fn an_acknowledgement_outside_the_batch_rescans() {
    assert_eq!(resume(&batch(5..=9), 2), Resume::Rescan);
    assert_eq!(resume(&batch(5..=9), 12), Resume::Rescan);
    assert_eq!(resume(&[], 3), Resume::Rescan);
}

/// A skipped line leaves a gap in the offsets, and the control plane acknowledges only what is
/// contiguous: the batch that holds the gap moves on once, and every batch after it is one the
/// shipper backs off on instead of posting again at once.
#[test]
fn batches_past_a_gap_in_the_offsets_are_stalled_ones() {
    let mut holed = batch(5..=7);
    holed.remove(1);
    assert_eq!(resume(&holed, 5), Resume::Rescan);
    assert!(
        !stalled(&holed, 5),
        "offset 5 was stored, so this is progress"
    );
    assert!(stalled(&batch(7..=9), 5), "nothing past the gap can be");
    assert!(!stalled(&batch(7..=9), 7));
}

#[test]
fn a_delivered_earlier_epoch_is_deleted_and_the_next_one_ships() {
    let directory = scratch("epochs");
    let old_epoch = {
        let journal = Journal::open(&directory, "r").expect("opens");
        journal.record(entry(201));
        journal.record(entry(200));
        wait_for(&journal, 2);
        AckFile::beside(journal.path()).store(2).expect("acked");
        journal.epoch().to_owned()
    };
    let journal = Journal::open(&directory, "r").expect("reopens");
    journal.record(entry(200));
    wait_for(&journal, 1);
    let source = Source {
        directory: directory.clone(),
        runner: "r".to_owned(),
        current_epoch: journal.epoch().to_owned(),
        written: journal.written_offset(),
        batch_lines: 10,
    };

    let (target, batch) = next_batch(None, &source).expect("next batch");

    assert_eq!(target.expect("current epoch").epoch, journal.epoch());
    assert_eq!(
        batch.iter().map(|line| line.offset).collect::<Vec<_>>(),
        vec![1]
    );
    let left: Vec<String> = epoch_files(&directory, "r")
        .expect("listed")
        .into_iter()
        .map(|(epoch, _)| epoch)
        .collect();
    assert_eq!(left, vec![journal.epoch().to_owned()]);
    assert!(!left.contains(&old_epoch));
    assert!(!directory.join(format!("r.{old_epoch}.acked")).exists());
}

#[test]
fn an_earlier_epoch_with_unacknowledged_lines_ships_first() {
    let directory = scratch("epochs-first");
    let old_epoch = {
        let journal = Journal::open(&directory, "r").expect("opens");
        journal.record(entry(201));
        journal.record(entry(200));
        wait_for(&journal, 2);
        AckFile::beside(journal.path()).store(1).expect("acked");
        journal.epoch().to_owned()
    };
    let journal = Journal::open(&directory, "r").expect("reopens");
    let source = Source {
        directory,
        runner: "r".to_owned(),
        current_epoch: journal.epoch().to_owned(),
        written: 0,
        batch_lines: 10,
    };

    let (target, batch) = next_batch(None, &source).expect("next batch");

    assert_eq!(target.expect("old epoch").epoch, old_epoch);
    assert_eq!(
        batch.iter().map(|line| line.offset).collect::<Vec<_>>(),
        vec![2]
    );
}

/// A write that failed part way and was made again once left a fragment in front of a whole
/// line. The line behind it ships, and so does everything after.
#[test]
fn a_line_behind_a_torn_fragment_still_ships() {
    use crate::runner::journal_reader::Reader;
    let path = scratch("torn").join("journal.ndjson");
    let line = |offset: u64| format!(r#"{{"runner":"r","boot_epoch":"e","offset":{offset}}}"#);
    std::fs::write(
        &path,
        format!(
            "{}\n{}{}\nnot a line\n{}\n",
            line(1),
            &line(2)[..17],
            line(2),
            line(3)
        ),
    )
    .expect("written");

    let mut reader = Reader::after(&path, 1).expect("positions past the first line");
    let shipped = reader.batch(10, u64::MAX).expect("reads");

    let offsets: Vec<u64> = shipped.iter().map(|line| line.offset).collect();
    assert_eq!(offsets, [2, 3]);
    assert_eq!(shipped[0].bytes, format!("{}\n", line(2)).into_bytes());
}

/// Epochs are named by the clock. Set back before a restart, it names the new boot's journal
/// before the one that still has lines to ship.
#[test]
fn an_unshipped_epoch_ships_before_the_current_one_whatever_its_name() {
    let directory = scratch("epochs-clock");
    let journal = Journal::open(&directory, "r").expect("opens");
    journal.record(entry(200));
    wait_for(&journal, 1);
    let later = format!("{}9", journal.epoch());
    std::fs::copy(journal.path(), directory.join(format!("r.{later}.ndjson"))).expect("copied");
    let source = Source {
        directory,
        runner: "r".to_owned(),
        current_epoch: journal.epoch().to_owned(),
        written: journal.written_offset(),
        batch_lines: 10,
    };

    let (target, batch) = next_batch(None, &source).expect("next batch");

    assert_eq!(target.expect("a target").epoch, later);
    assert_eq!(batch.len(), 1);
}

/// One journal line of its own epoch, newline included.
fn line(offset: u64) -> String {
    format!(r#"{{"runner":"r","boot_epoch":"0","offset":{offset}}}"#) + "\n"
}

/// A line nothing can be read of, as long as another one.
fn unreadable() -> String {
    "?".repeat(line(2).len() - 1) + "\n"
}

/// What the next read of `target` ships, when the answer to it is `stored`.
fn due(target: &mut Target, stored: u64) -> Vec<u64> {
    let batch = target.reader.batch(10, u64::MAX).expect("reads");
    // Nothing is posted, and so nothing answered, when there is nothing to ship.
    if !batch.is_empty() {
        target.follow(&batch, stored).expect("follows");
        target.acked = stored;
    }
    batch.iter().map(|line| line.offset).collect()
}

/// Behind a gap every retry is answered with the same acknowledgement, and each used to read the
/// whole journal again to find the place it had just been at.
#[test]
fn a_batch_nothing_was_stored_of_is_read_again_from_its_own_start() {
    let path = scratch("stalled").join("r.0.ndjson");
    let written = |lines: [String; 3]| std::fs::write(&path, lines.concat()).expect("written");
    written([line(1), unreadable(), line(3)]);
    AckFile::beside(&path).store(1).expect("acked");
    let mut target = Target::open("0".to_owned(), path.clone()).expect("opens");
    assert_eq!(due(&mut target, 1), [3]);

    // A read from the start would take the first line, were it another now, for one that is due.
    written([line(9), unreadable(), line(3)]);
    assert_eq!(due(&mut target, 1), [3]);

    // The gap itself is looked at again, so one mended by hand ships without a restart.
    written([line(1), line(2), line(3)]);
    assert_eq!(due(&mut target, 1), [2, 3]);
}

/// The read that skips the line can end with it, and be answered in full.
#[test]
fn a_line_mended_after_the_read_that_skipped_it_was_answered_still_ships() {
    let path = scratch("skipped-last").join("r.0.ndjson");
    let written = |lines: &[String]| std::fs::write(&path, lines.concat()).expect("written");
    written(&[line(1), unreadable()]);
    let mut target = Target::open("0".to_owned(), path.clone()).expect("opens");
    assert_eq!(due(&mut target, 1), [1]);
    assert!(due(&mut target, 1).is_empty());

    written(&[line(1), unreadable(), line(3)]);
    assert_eq!(due(&mut target, 1), [3]);
    written(&[line(1), line(2), line(3)]);
    assert_eq!(due(&mut target, 1), [2, 3]);
}

/// A post that fails, as while the control plane is deployed, is no reason to pass the gap.
#[tokio::test]
async fn a_line_mended_after_a_failed_post_still_ships() {
    let directory = scratch("failed-post");
    let path = directory.join("r.0.ndjson");
    std::fs::write(&path, [line(1), unreadable(), line(3)].concat()).expect("written");
    AckFile::beside(&path).store(1).expect("acked");
    let target = Target::open("0".to_owned(), path.clone()).expect("opens");
    let mut shipper = Shipper {
        client: Arc::new(unreachable_control_plane()),
        journal: Journal::open(&directory, "r").expect("opens"),
        batch_lines: 10,
        target: Some(target),
        sender: None,
    };
    shipper.ship_batch().await.expect_err("nothing listens");

    std::fs::write(&path, [line(1), line(2), line(3)].concat()).expect("mended");
    let mut target = shipper.target.expect("still the target");
    assert_eq!(due(&mut target, 1), [2, 3]);
}

/// A client of a port nothing listens on.
fn unreachable_control_plane() -> Client {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/runner");
    let closed = std::net::TcpListener::bind("127.0.0.1:0")
        .and_then(|listener| listener.local_addr())
        .expect("a free port");
    let link = ControlPlaneConfig {
        url: format!("https://{closed}"),
        server_name: Some("localhost".to_owned()),
        ca: fixtures.join("ca.pem"),
        certificate: fixtures.join("peer.pem"),
        private_key: fixtures.join("peer-key.pem"),
    };
    let store = CertificateStore::load(link.certificate.clone(), link.private_key.clone());
    Client::new(&link, &Arc::new(store.expect("loaded"))).expect("client")
}
