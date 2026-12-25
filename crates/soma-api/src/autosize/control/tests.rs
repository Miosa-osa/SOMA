use soma_local::{CpuResize, MemoryResize};

use super::*;
use crate::autosize::{Policy, set};

/// A machine held by this process that may use one of its four processors. Its host answers a
/// question and, because a command runs, no change. It counts the changes asked for.
#[derive(Default)]
struct Commanded(std::sync::atomic::AtomicUsize);

impl Commanded {
    fn changes(&self) -> usize {
        self.0.load(std::sync::atomic::Ordering::SeqCst)
    }
}

impl Machines for Commanded {
    fn resize(
        &self,
        _instance: &InstanceId,
        request: ResizeRequest,
    ) -> Result<ResizeOutcome, ResizeFailure> {
        if request != ResizeRequest::default() {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            return Err(ResizeFailure::Unavailable);
        }
        Ok(ResizeOutcome {
            host_pid: std::process::id(),
            cpu: CpuResize {
                state: DimensionState::Unchanged,
                requested: None,
                applied: 1,
                booted: 4,
                reason: None,
            },
            memory: MemoryResize {
                state: DimensionState::Unchanged,
                requested_mb: None,
                plugged_mb: 0,
                total_mb: 1 << 20,
                booted_mb: 1 << 20,
                ceiling_mb: 1 << 20,
                reason: None,
            },
        })
    }

    fn holds(&self, _instance: &InstanceId) -> Option<bool> {
        Some(true)
    }
}

/// A sandbox whose range calls for more processors than it may use.
fn sized(digits: &str) -> InstanceId {
    let instance = InstanceId::new(digits.repeat(16)).expect("instance");
    set(
        &instance,
        Some(Policy {
            min_cpu: 2,
            max_cpu: 4,
            min_memory_mb: 1 << 20,
            max_memory_mb: 1 << 20,
        }),
    );
    instance
}

#[test]
fn a_change_is_not_asked_for_once_the_size_changed_after_it_was_decided() {
    let instance = sized("d4");
    let host = Commanded::default();
    tick(&host, &instance);
    let decided = || {
        let (known, reading) = ask(&host, &instance, None).expect("the host answers");
        let changes = sandboxes()[instance.as_str()].changes;
        due(&instance, known, reading, changes).expect("more processors are due")
    };

    let stale = decided();
    size_changed(&instance);
    apply(&host, &instance, &stale);
    assert_eq!(host.changes(), 0, "the owner's size would be replaced");

    apply(&host, &instance, &decided());
    assert_eq!(host.changes(), 1);
}

#[test]
fn a_rise_in_memory_is_measured_from_the_first_reading_of_a_command_that_refuses_a_change() {
    let instance = sized("c9");
    let host = Commanded::default();

    // The first reading has none before it to be compared with. The second calls for processors.
    tick(&host, &instance);
    tick(&host, &instance);

    let all = sandboxes();
    let entry = all.get(instance.as_str()).expect("entry");
    assert!(entry.problem.is_some(), "a change was refused");
    let first = entry.last.map(|sample| sample.memory_used_mb);
    assert!(first.is_some());
    assert_eq!(entry.calm.baseline_mb, first);
}

#[test]
fn the_history_of_a_sizing_that_ended_is_dropped_an_hour_after_its_last_change() {
    let changed = |digits: &str, seconds_ago| {
        let instance = sized(digits);
        let change = Change {
            at_unix: unix_now() - seconds_ago,
            dimension: "cpu",
            from: 1,
            to: 2,
        };
        let mut all = sandboxes();
        let entry = all.get_mut(instance.as_str()).expect("entry");
        entry.history.push_back(change);
        drop(all);
        instance
    };
    let [on, recent, old, at_work] = [("a7", 7_200), ("b7", 3_000), ("c7", 7_200), ("d7", 7_200)]
        .map(|(d, ago)| changed(d, ago));
    for ended in [&recent, &old, &at_work] {
        set(ended, None);
    }
    // A reading that is not finished may still add a change.
    let reading = AtWork::begin(at_work.as_str()).expect("no other reading");
    let held = |instance: &InstanceId| sandboxes().contains_key(instance.as_str());

    // Not a whole round, which would read the sandboxes of the other tests here.
    forget_ended();
    assert_eq!(
        [&on, &recent, &old, &at_work].map(held),
        [true, true, false, true]
    );

    drop(reading);
    forget_ended();
    assert!(!held(&at_work));
}

#[test]
fn a_dimension_that_failed_to_change_is_not_recorded_as_changed() {
    let instance = sized("e5");
    let host = Commanded::default();
    tick(&host, &instance);
    let (known, reading) = ask(&host, &instance, None).expect("the host answers");
    let changes = sandboxes()[instance.as_str()].changes;
    let due = due(&instance, known, reading, changes).expect("more processors are due");

    let mut outcome = host
        .resize(&instance, ResizeRequest::default())
        .expect("an answer");
    outcome.cpu.applied = 2;
    outcome.memory.state = DimensionState::Failed;
    outcome.memory.total_mb = 1024;
    record(&instance, &due, &outcome);

    let all = sandboxes();
    let entry = all.get(instance.as_str()).expect("entry");
    let dimensions: Vec<_> = entry
        .history
        .iter()
        .map(|change| change.dimension)
        .collect();
    assert_eq!(dimensions, ["cpu"]);
    let last = entry.last.expect("a sample");
    assert_eq!((last.cpu_limit, last.memory_total_mb), (2, 1 << 20));
}
