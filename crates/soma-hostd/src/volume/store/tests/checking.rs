//! A volume whose filesystem is being checked keeps out its own readers and writers, and nobody
//! else's.

use std::{
    sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel},
    time::Duration,
};

use super::*;

/// Long enough for a request nothing holds up, on a busy machine.
const ANSWERED: Duration = Duration::from_secs(20);
/// How long a request that must wait is watched for not doing so.
const WATCHED: Duration = Duration::from_millis(200);

/// A check of volume 2 and a create of volume 9 say they began and end when they are told to; any
/// other ends at once.
struct Slow {
    began: Mutex<Sender<()>>,
    end: Mutex<Receiver<()>>,
}

impl Slow {
    fn hold(&self) {
        self.began.lock().expect("lock").send(()).expect("told");
        let end = self.end.lock().expect("lock");
        end.recv_timeout(ANSWERED).expect("ended");
    }
}

impl VolumeRepair for Slow {
    fn create(&self, created: VolumeId, file: &Path, _size: u64) -> Result<(), CreateError> {
        if created == volume(9) {
            self.hold();
        }
        fs::write(file, b"").map_err(|_| CreateError::Tool(-1))
    }

    fn repair(&self, checked: VolumeId, _file: &Path) -> RepairReceipt {
        if checked == volume(2) {
            self.hold();
        }
        RepairReceipt::new(checked, RepairOutcome::Clean, 0, 0)
    }
}

type Request = fn(&DirectoryVolumes) -> Result<(), VolumeError>;

/// Runs `request` on its own thread and answers what it says once it is done.
fn asked<T: Send + 'static>(
    volumes: &Arc<DirectoryVolumes>,
    request: impl FnOnce(&DirectoryVolumes) -> T + Send + 'static,
) -> Receiver<T> {
    let (answer, answered) = channel();
    let volumes = Arc::clone(volumes);
    std::thread::spawn(move || {
        let _gone = answer.send(request(&volumes));
    });
    answered
}

fn slow() -> (
    tempfile::TempDir,
    Arc<DirectoryVolumes>,
    Receiver<()>,
    Sender<()>,
) {
    let directory = tempfile::tempdir().expect("temp dir");
    let ((began, told), (end, ended)) = (channel(), channel());
    let repairs = Slow {
        began: Mutex::new(began),
        end: Mutex::new(ended),
    };
    let volumes = Arc::new(with_repairs(&directory, Box::new(repairs)));
    (directory, volumes, told, end)
}

/// A guest that restarts asks what its Instance owns while another tenant's volume is checked.
#[test]
fn a_slow_check_of_one_volume_holds_up_no_request_for_another() {
    let (_work, volumes, begun, end) = slow();
    volumes.attach(&attach(1, 1, 1, 10)).expect("attaches");
    let checking = asked(&volumes, |volumes| volumes.attach(&attach(2, 2, 2, 10)));
    begun.recv_timeout(ANSWERED).expect("the check began");

    let owned = asked(&volumes, |volumes| volumes.owned(instance(1)));
    let owned = owned.recv_timeout(ANSWERED / 2).expect("answered");
    assert_eq!(owned.expect("owned").volume, volume(1));
    let others = asked(&volumes, |volumes| {
        volumes.binding(instance(1))?;
        volumes.detach(&detach(1, 1, 3))?;
        volumes.attach(&attach(3, 3, 4, 10))?;
        volumes.destroy(volume(1), instance(1))
    });
    let others = others.recv_timeout(ANSWERED / 2).expect("answered");
    others.expect("each is served");

    end.send(()).expect("ends");
    let attached = checking.recv_timeout(ANSWERED).expect("answered");
    assert_eq!(attached.expect("attaches").volume, volume(2));
}

#[test]
fn nothing_reads_or_changes_a_volume_while_it_is_checked() {
    let (_work, volumes, begun, end) = slow();
    let first = asked(&volumes, |volumes| volumes.attach(&attach(2, 2, 1, 10)));
    begun.recv_timeout(ANSWERED).expect("the check began");
    end.send(()).expect("ends");
    let first = first.recv_timeout(ANSWERED).expect("answered");
    first.expect("attaches");

    let requests: [Request; 5] = [
        |volumes| volumes.owned(instance(2)).map(|_| ()),
        |volumes| volumes.inspect(volume(2)).map(|_| ()),
        // The Instance the check is for may not be given a second volume meanwhile.
        |volumes| match volumes.attach(&attach(4, 2, 3, 10)) {
            Err(VolumeError::Busy("the Instance already owns another volume")) => Ok(()),
            other => panic!("{other:?}"),
        },
        |volumes| volumes.detach(&detach(2, 2, 4)).map(|_| ()),
        |volumes| volumes.destroy(volume(2), instance(2)),
    ];
    for request in requests {
        let checking = asked(&volumes, |volumes| volumes.binding(instance(2)));
        begun.recv_timeout(ANSWERED).expect("the check began");
        let waiting = asked(&volumes, request);
        assert_eq!(
            waiting.recv_timeout(WATCHED),
            Err(RecvTimeoutError::Timeout),
            "a request for the checked volume waits for the check"
        );
        end.send(()).expect("ends");
        let bound = checking.recv_timeout(ANSWERED).expect("answered");
        assert_eq!(bound.expect("binds").volume, volume(2));
        let served = waiting.recv_timeout(ANSWERED).expect("answered");
        served.expect("served after the check");
    }
    assert!(volumes.inspect(volume(2)).is_err(), "the last destroyed it");
}

/// The room a create was admitted on is taken only once its filesystem is written, so the next
/// create measures the root after that.
#[test]
fn a_create_measures_the_room_only_after_the_create_before_it_has_used_its_part() {
    let (_work, volumes, begun, end) = slow();
    volumes.attach(&attach(1, 1, 1, 10)).expect("attaches");
    let first = asked(&volumes, |volumes| volumes.attach(&attach(9, 9, 2, 10)));
    begun.recv_timeout(ANSWERED).expect("the create began");

    let second = asked(&volumes, |volumes| volumes.attach(&attach(3, 3, 3, 10)));
    assert_eq!(
        second.recv_timeout(WATCHED),
        Err(RecvTimeoutError::Timeout),
        "a second create is not admitted on the room the first one is using"
    );
    let start = asked(&volumes, |volumes| volumes.binding(instance(1)));
    let start = start.recv_timeout(ANSWERED / 2).expect("answered");
    assert_eq!(start.expect("binds").volume, volume(1));

    end.send(()).expect("ends");
    for (created, byte) in [(first, 9), (second, 3)] {
        let created = created.recv_timeout(ANSWERED).expect("answered");
        assert_eq!(created.expect("attaches").volume, volume(byte));
    }
}

/// A tool that hangs keeps its own request and no other: those that wait for it are refused after
/// a while, and it goes on to its end.
#[test]
fn a_request_that_waited_too_long_for_a_tool_is_refused_as_busy_and_the_tool_goes_on() {
    for held in [2, 9] {
        let (_work, mut volumes, begun, end) = slow();
        Arc::get_mut(&mut volumes).expect("one owner").patience = WATCHED;
        let hanging = asked(&volumes, move |volumes| {
            volumes.attach(&attach(held, held, 1, 10))
        });
        begun.recv_timeout(ANSWERED).expect("the tool began");

        let read = asked(&volumes, move |volumes| volumes.inspect(volume(held)));
        let read = read.recv_timeout(ANSWERED / 2).expect("answered");
        assert!(matches!(read, Err(VolumeError::Busy(_))));
        // Only the create of volume 9 is still in the way of another one.
        let another = asked(&volumes, |volumes| volumes.attach(&attach(3, 3, 2, 10)));
        let another = another.recv_timeout(ANSWERED / 2).expect("answered");
        assert_eq!(matches!(another, Err(VolumeError::Busy(_))), held == 9);
        assert_eq!(volumes.inspect(volume(3)).is_ok(), held == 2);

        end.send(()).expect("ends");
        let attached = hanging.recv_timeout(ANSWERED).expect("answered");
        assert_eq!(attached.expect("attaches").volume, volume(held));
        volumes.attach(&attach(3, 3, 2, 10)).expect("asked again");
    }
}

/// The service forgets the owner of a volume it is told is not there, and a copy whose client died
/// goes on and is attached to its child all the same.
#[cfg(target_os = "linux")]
#[test]
fn a_volume_a_checkpoint_is_being_copied_to_is_busy_and_not_missing() {
    fn made() -> VolumeId {
        VolumeId::of_fork(instance(5)).expect("volume")
    }
    let (_work, volumes, begun, end) = slow();
    let attaching = asked(&volumes, |volumes| volumes.attach(&attach(2, 2, 1, 10)));
    begun.recv_timeout(ANSWERED).expect("the check began");
    // The copy waits for the check of its source, as it would for the disk.
    let copying = asked(&volumes, |volumes| {
        volumes.clone_checkpoint(&crate::volume::CheckpointVolumeRequest {
            source: instance(2),
            destination: instance(5),
            checkpoint: operation(6),
            generation: GenerationId::new([7; 32]).expect("nonzero"),
            digest: fingerprint(8),
        })
    });
    let requests: [Request; 3] = [
        |volumes| volumes.owned(instance(5)).map(|_| ()),
        |volumes| volumes.inspect(made()).map(|_| ()),
        |volumes| volumes.destroy(made(), instance(5)),
    ];
    let started = std::time::Instant::now();
    while !matches!(requests[0](&volumes), Err(VolumeError::Busy(_))) {
        assert!(started.elapsed() < ANSWERED, "the copy is not known");
        std::thread::yield_now();
    }
    for request in requests {
        assert!(matches!(request(&volumes), Err(VolumeError::Busy(_))));
    }

    end.send(()).expect("ends");
    let attached = attaching.recv_timeout(ANSWERED).expect("answered");
    attached.expect("attaches");
    // Its checkpoint is of another Generation than the source, so there will be no copy.
    let copied = copying.recv_timeout(ANSWERED).expect("answered");
    assert_eq!(copied.err(), Some(VolumeError::ChangedIntent));
    assert!(matches!(
        volumes.owned(instance(5)),
        Err(VolumeError::Missing(_))
    ));
    volumes
        .destroy(made(), instance(5))
        .expect("nothing is there");
}
