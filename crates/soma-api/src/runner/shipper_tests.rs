use super::{Resume, Source, Target, next_batch, resume, stalled};
use crate::runner::{
    journal::{
        Journal,
        tests::{entry, scratch, wait_for},
    },
    journal_reader::{AckFile, ShippedLine, epoch_files},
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

/// Behind a gap every retry is answered with the same acknowledgement, and each used to read the
/// whole journal again to find the place it had just been at.
#[test]
fn a_batch_nothing_was_stored_of_is_read_again_from_its_own_start() {
    let path = scratch("stalled").join("r.e.ndjson");
    let line =
        |offset: u64| format!(r#"{{"runner":"r","boot_epoch":"e","offset":{offset}}}"#) + "\n";
    let written = |lines: [&str; 3]| std::fs::write(&path, lines.concat()).expect("written");
    let unreadable = "?".repeat(line(2).len() - 1) + "\n";
    written([&line(1), &unreadable, &line(3)]);
    AckFile::beside(&path).store(1).expect("acked");
    let mut target = Target::open("e".to_owned(), path.clone()).expect("opens");
    let due = |target: &mut Target| {
        let batch = target.reader.batch(10, u64::MAX).expect("reads");
        target.follow(&batch, 1).expect("follows");
        batch.iter().map(|line| line.offset).collect::<Vec<_>>()
    };
    assert_eq!(due(&mut target), [3]);

    // A read from the start would take the first line, were it another now, for one that is due.
    written([&line(9), &unreadable, &line(3)]);
    assert_eq!(due(&mut target), [3]);

    // The gap itself is looked at again, so one mended by hand ships without a restart.
    written([&line(1), &line(2), &line(3)]);
    assert_eq!(due(&mut target), [2, 3]);
}
