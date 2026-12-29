use super::*;

fn sample(instance: &str, bundle: &str, bytes_out: u64) -> Sample {
    Sample {
        instance: instance.to_owned(),
        bundle: bundle.to_owned(),
        bytes_out,
        packets_out: 3,
        reading: Reading::Live,
    }
}

fn named(instance: &str, bundle: &str) -> Named {
    Named {
        instance: instance.to_owned(),
        bundle: bundle.to_owned(),
    }
}

fn counted(bytes_out: u64) -> Usage {
    Usage {
        bytes_out,
        packets_out: 3,
        ..Usage::default()
    }
}

/// A bundle left out of one snapshot reads to a meter as gone, and its next appearance as a
/// bundle that starts from nothing.
#[test]
fn a_bundle_whose_counters_cannot_be_read_keeps_the_last_ones_read() {
    let mut last = BTreeMap::new();
    let first = assemble(
        &mut last,
        &[(named("aa", "01"), Some(counted(500)))],
        Vec::new(),
    );
    assert_eq!(first, vec![sample("aa", "01", 500)]);

    let unread = assemble(&mut last, &[(named("aa", "01"), None)], Vec::new());
    assert_eq!(
        unread,
        vec![Sample {
            reading: Reading::Stale,
            ..sample("aa", "01", 500)
        }]
    );
    // And again: the counters are kept for as long as the bundle is unreleased.
    let still = assemble(&mut last, &[(named("aa", "01"), None)], Vec::new());
    assert_eq!(still, unread);

    // A bundle never read has nothing to keep, and nothing was reported for it.
    let never = assemble(&mut last, &[(named("bb", "02"), None)], Vec::new());
    assert!(never.is_empty());
}

#[test]
fn a_released_bundle_is_written_once_with_its_final_counters_ahead_of_the_live_ones() {
    let gone = Sample {
        reading: Reading::Released,
        ..sample("aa", "01", 900)
    };
    let mut last = BTreeMap::from([("01".to_owned(), sample("aa", "01", 500))]);
    // The ledger still listed the bundle while its teardown ran, so its read failed, and the
    // Instance already holds its next bundle.
    let samples = assemble(
        &mut last,
        &[
            (named("aa", "01"), None),
            (named("aa", "02"), Some(counted(7))),
        ],
        vec![gone.clone()],
    );
    assert_eq!(samples, vec![gone, sample("aa", "02", 7)]);

    // The release was not complete, so the ledger goes on listing the bundle after its final
    // counters have left the snapshot. Read or not, it is not written again below them.
    for lingering in [None, Some(counted(500))] {
        let later = assemble(
            &mut last,
            &[
                (named("aa", "01"), lingering),
                (named("aa", "02"), Some(counted(7))),
            ],
            Vec::new(),
        );
        assert_eq!(later, vec![sample("aa", "02", 7)]);
    }
}

#[test]
fn a_released_bundle_is_carried_for_the_retention_and_at_least_once() {
    let start = Instant::now();
    let retention = Duration::from_mins(5);
    let mut released = Released::off();
    // Nothing is kept while no snapshot is written.
    released.push(sample("aa", "01", 1), start);
    assert!(released.due(start, retention).is_empty());

    released.turn_on();
    released.push(sample("aa", "01", 900), start);
    // The first snapshot after it may come later than the retention: it still carries it.
    let late = start + Duration::from_mins(9);
    assert_eq!(released.due(late, retention), vec![sample("aa", "01", 900)]);
    released.written();
    assert!(released.due(late, retention).is_empty());

    released.push(sample("bb", "02", 5), late);
    let soon = late + Duration::from_mins(1);
    assert_eq!(released.due(soon, retention), vec![sample("bb", "02", 5)]);
    released.written();
    assert_eq!(released.due(soon, retention), vec![sample("bb", "02", 5)]);
    assert!(
        released
            .due(late + Duration::from_mins(6), retention)
            .is_empty()
    );
}

/// The final counters are read once, so a file that cannot be written for longer than the
/// retention must not cost a meter the last bytes of a bundle.
#[test]
fn a_released_bundle_outlasts_every_snapshot_that_could_not_be_written() {
    let dir = tempfile::tempdir().expect("tempdir");
    let missing = dir.path().join("later");
    let path = missing.join("usage.json");
    let start = Instant::now();
    let released = Mutex::new(Released::off());
    released.lock().expect("lock").turn_on();
    released
        .lock()
        .expect("lock")
        .push(sample("aa", "01", 900), start);

    let mut last = BTreeMap::new();
    for minutes in [1, 4, 9] {
        let now = start + Duration::from_mins(minutes);
        publish(&path, &released, &mut last, &[], now).expect_err("the directory is missing");
    }
    fs::create_dir(&missing).expect("the directory is back");
    let now = start + Duration::from_mins(10);
    publish(&path, &released, &mut last, &[], now).expect("written");
    let text = fs::read_to_string(&path).expect("read");
    assert!(text.contains("\"bytes_out\":900"), "{text}");

    // Written once, and past the retention: it leaves the next one.
    publish(&path, &released, &mut last, &[], now).expect("written");
    let text = fs::read_to_string(&path).expect("read");
    assert!(text.contains("\"bundles\":[]"), "{text}");
}

#[test]
fn the_snapshot_is_off_without_a_path() {
    assert_eq!(Config::parse(None, Some("10")), None);
    assert_eq!(Config::parse(Some("  "), None), None);
}

#[test]
fn the_interval_defaults_and_has_a_floor() {
    let default = Config::parse(Some("/run/u.json"), None).expect("on");
    assert_eq!(default.interval, Duration::from_secs(30));
    let floor = Config::parse(Some("/run/u.json"), Some("1")).expect("on");
    assert_eq!(floor.interval, Duration::from_secs(5));
    let junk = Config::parse(Some("/run/u.json"), Some("soon")).expect("on");
    assert_eq!(junk.interval, Duration::from_secs(30));
    let set = Config::parse(Some("/run/u.json"), Some("60")).expect("on");
    assert_eq!(set.interval, Duration::from_secs(60));
}

#[test]
fn samples_render_as_one_json_document() {
    let text = render(
        &[
            sample("0a0b0c0d0e0f00112233445566778899", "01020304", 123),
            sample("ffeeddccbbaa99887766554433221100", "05060708", 0),
        ],
        1_700_000_000_000,
    );
    assert_eq!(
        text,
        "{\"version\":1,\"sampled_at_unix_ms\":1700000000000,\"bundles\":[\
         {\"instance\":\"0a0b0c0d0e0f00112233445566778899\",\"bundle\":\"01020304\",\"bytes_out\":123,\"packets_out\":3},\
         {\"instance\":\"ffeeddccbbaa99887766554433221100\",\"bundle\":\"05060708\",\"bytes_out\":0,\"packets_out\":3}]}\n"
    );
}

/// The marks are additions to an entry a version 1 reader already understands.
#[test]
fn a_released_and_a_stale_entry_are_marked_after_the_counters() {
    let text = render(
        &[
            Sample {
                reading: Reading::Released,
                ..sample("0a", "01", 9)
            },
            Sample {
                reading: Reading::Stale,
                ..sample("0b", "02", 4)
            },
        ],
        5,
    );
    assert_eq!(
        text,
        "{\"version\":1,\"sampled_at_unix_ms\":5,\"bundles\":[\
         {\"instance\":\"0a\",\"bundle\":\"01\",\"bytes_out\":9,\"packets_out\":3,\"released\":true},\
         {\"instance\":\"0b\",\"bundle\":\"02\",\"bytes_out\":4,\"packets_out\":3,\"stale\":true}]}\n"
    );
}

#[test]
fn no_bundles_still_renders_a_valid_document() {
    assert_eq!(
        render(&[], 5),
        "{\"version\":1,\"sampled_at_unix_ms\":5,\"bundles\":[]}\n"
    );
}

#[test]
fn the_file_is_replaced_whole() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("usage.json");
    write(&path, "first\n").expect("first");
    write(&path, "second\n").expect("second");
    assert_eq!(fs::read_to_string(&path).expect("read"), "second\n");
    assert!(!dir.path().join("usage.tmp").exists());
}

#[test]
fn hex_is_lowercase_and_fixed_width() {
    assert_eq!(hex(&[0x0a, 0xff, 0x00]), "0aff00");
}
