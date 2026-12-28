//! Adding to a file: in place when it exists, and what an append that stopped says it may have done.

use serde_json::json;
use soma::{BackendFailureKind, FileRefusal, ManagedFailure};

use super::{MemoryGuest, perform};
use crate::runner::files::{FileCall, Params, Plan, Stop};

fn write(guest: &mut MemoryGuest, body: &serde_json::Value) -> (u16, serde_json::Value) {
    perform(guest, FileCall::Write, None, &body.to_string())
}

#[test]
fn an_append_adds_to_an_existing_file_and_creates_a_missing_one() {
    let mut guest = MemoryGuest::default();
    guest.seed_file("/var/log/app.log", b"one\n");
    let (status, body) = write(
        &mut guest,
        &json!({"path": "/var/log/app.log", "content": "two\n", "append": true}),
    );
    assert_eq!(
        (status, body["file"]["size_bytes"].as_u64()),
        (201, Some(8))
    );
    assert_eq!(guest.file("/var/log/app.log"), Some(&b"one\ntwo\n"[..]));
    // Nothing is asked after its bytes have landed: that could wait, or fail, for no reason.
    assert_eq!(guest.log, ["stat", "write_range", "write_range"]);

    write(
        &mut guest,
        &json!({"path": "/var/log/fresh.log", "content": "a", "append": true}),
    );
    assert_eq!(guest.file("/var/log/fresh.log"), Some(&b"a"[..]));
}

/// Appends `content` to `/tmp/log`, which stops, and says how.
fn stopped_append(guest: &mut MemoryGuest, content: &str) -> Stop {
    let body = json!({"path": "/tmp/log", "content": content, "append": true}).to_string();
    let params = Params::read(None, body.as_bytes()).expect("params");
    let plan = Plan::of(FileCall::Write, &params).expect("plan");
    plan.run(guest).expect_err("the append stopped")
}

/// An append of two transfers whose sandbox gives `failure` once `answered` operations were done:
/// how it stopped, and how many bytes the file then holds.
fn append_stopped(answered: usize, failure: BackendFailureKind) -> (Stop, usize) {
    let mut guest = MemoryGuest::default();
    guest.seed_file("/tmp/log", b"one\n");
    guest.answers_left = Some(answered);
    guest.unreachable = Some(ManagedFailure::Backend(failure));
    let stop = stopped_append(&mut guest, &"a".repeat(soma::MAX_FILE_BYTES + 1));
    (stop, guest.file("/tmp/log").expect("the file").len())
}

#[test]
fn an_append_that_may_have_landed_in_part_is_not_answered_as_one_to_retry() {
    let busy = BackendFailureKind::MachineBusy;
    // The size of the file is read and the file is opened before the first transfer.
    let (stop, held) = append_stopped(3, busy);
    assert_eq!(
        (stop, held),
        (Stop::PartlyAppended, 4 + soma::MAX_FILE_BYTES)
    );
    let (stop, _) = append_stopped(2, BackendFailureKind::Unavailable);
    assert_eq!(stop, Stop::PartlyAppended, "its outcome is unknown");

    let (stop, held) = append_stopped(2, busy);
    assert_eq!(
        (stop, held),
        (Stop::Failed(ManagedFailure::Backend(busy)), 4)
    );
}

#[test]
fn an_append_refused_inside_a_transfer_is_not_answered_as_having_added_nothing() {
    let mut guest = MemoryGuest::default();
    guest.seed_file("/tmp/log", b"one\n");
    // The workload renamed the file away between two records of the transfer.
    guest.refuse_bytes = Some(FileRefusal::NotFound);
    guest.bytes_that_land = 2;

    let stop = stopped_append(&mut guest, "two\n");

    assert_eq!(guest.file("/tmp/log"), Some(&b"one\ntw"[..]));
    assert_eq!(stop, Stop::PartlyAppended);

    // A path that cannot be opened for writing keeps its own answer.
    let mut guest = MemoryGuest::default();
    guest.seed_directory("/tmp/log");
    let stop = stopped_append(&mut guest, "two\n");
    assert_eq!(stop, Stop::Refused(FileRefusal::WrongKind));
}

#[test]
fn an_append_that_creates_its_file_is_unsafe_to_retry_only_from_the_rename_on() {
    let lost = ManagedFailure::Backend(BackendFailureKind::Unavailable);
    let steps = [
        "stat",
        "stat",
        "mkdir",
        "write_range",
        "chmod",
        "list",
        "write_range",
        "rename",
    ];
    for (answered, step) in steps.into_iter().enumerate() {
        let mut guest = MemoryGuest {
            answers_left: Some(answered),
            unreachable: Some(lost.clone()),
            ..MemoryGuest::default()
        };

        let stop = stopped_append(&mut guest, "a");

        assert_eq!(guest.log[answered], step);
        let expected = match step {
            "rename" => Stop::PartlyAppended,
            _ => Stop::Failed(lost.clone()),
        };
        assert_eq!(stop, expected, "{step}");
    }
}
