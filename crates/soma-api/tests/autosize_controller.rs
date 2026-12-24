//! The automatic sizing beside machines whose hosts are busy, in a process of its own because a
//! round reads every sandbox the process sizes.
#![cfg(target_os = "linux")]

use std::{
    collections::HashMap,
    sync::{
        Arc, Barrier, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use soma::InstanceId;
use soma_api::autosize::{Machines, Policy, round, set, view};
use soma_local::{
    CpuResize, DimensionState, MemoryResize, ResizeFailure, ResizeOutcome, ResizeRequest,
};

/// Machines held by this test's own process, with eight processors each.
struct Hosts {
    asked: Mutex<HashMap<String, Vec<Option<u16>>>>,
    /// The sandbox whose host takes a request and does not answer it.
    hung: InstanceId,
    /// The sandbox that is held and does not run.
    stopped: InstanceId,
    release: Barrier,
    /// Whether every other host is running a command and hears nobody.
    busy: AtomicBool,
}

impl Hosts {
    fn asked(&self, instance: &InstanceId) -> Vec<Option<u16>> {
        let asked = self.asked.lock().expect("asked");
        asked.get(instance.as_str()).cloned().unwrap_or_default()
    }
}

impl Machines for Hosts {
    fn resize(
        &self,
        instance: &InstanceId,
        request: ResizeRequest,
    ) -> Result<ResizeOutcome, ResizeFailure> {
        self.asked
            .lock()
            .expect("asked")
            .entry(instance.as_str().to_owned())
            .or_default()
            .push(request.cpu_count);
        if *instance == self.hung {
            self.release.wait();
            return Err(ResizeFailure::Unavailable);
        }
        if *instance == self.stopped {
            return Err(ResizeFailure::NotFound);
        }
        if self.busy.load(Ordering::SeqCst) {
            return Err(ResizeFailure::Unavailable);
        }
        let memory = MemoryResize {
            state: DimensionState::Unchanged,
            requested_mb: None,
            plugged_mb: 0,
            total_mb: 1_024,
            booted_mb: 1_024,
            ceiling_mb: 1_024,
            reason: None,
        };
        let cpu = CpuResize {
            state: DimensionState::AppliedLive,
            requested: request.cpu_count,
            applied: request.cpu_count.unwrap_or(8),
            booted: 8,
            reason: None,
        };
        Ok(ResizeOutcome {
            host_pid: std::process::id(),
            cpu,
            memory,
        })
    }

    fn holds(&self, _instance: &InstanceId) -> Option<bool> {
        Some(true)
    }
}

/// Rounds, until `done`.
fn rounds_until(machines: &Arc<dyn Machines>, what: &str, done: impl Fn() -> bool) {
    let started = Instant::now();
    while !done() {
        assert!(started.elapsed() < Duration::from_secs(20), "{what}");
        round(machines);
        thread::sleep(Duration::from_millis(20));
    }
}

fn sized(digit: &str, max_cpu: u16) -> InstanceId {
    let instance = InstanceId::new(digit.repeat(32)).expect("instance");
    let policy = Policy {
        min_cpu: 1,
        max_cpu,
        min_memory_mb: 1_024,
        max_memory_mb: 1_024,
    };
    set(&instance, Some(policy));
    instance
}

#[test]
fn a_hung_sandbox_holds_up_no_other_and_a_busy_one_is_changed_once_it_is_free() {
    let hung = sized("a", 8);
    let other = sized("b", 8);
    let stopped = InstanceId::new("c".repeat(32)).expect("instance");
    let hosts = Arc::new(Hosts {
        asked: Mutex::default(),
        hung: hung.clone(),
        stopped: stopped.clone(),
        release: Barrier::new(2),
        busy: AtomicBool::new(false),
    });
    let machines: Arc<dyn Machines> = hosts.clone();

    rounds_until(&machines, "the other is read", || {
        view(&other).usage.is_some()
    });
    rounds_until(&machines, "the hung one is asked", || {
        !hosts.asked(&hung).is_empty()
    });

    // Its range now ends below what it has, while its host runs a command.
    hosts.busy.store(true, Ordering::SeqCst);
    assert_eq!(sized("b", 4), other);
    rounds_until(&machines, "the change is asked for again", || {
        hosts.asked(&other).iter().flatten().count() >= 3
    });
    assert!(view(&other).problem.is_some());
    hosts.busy.store(false, Ordering::SeqCst);
    rounds_until(&machines, "the change is made", || {
        !view(&other).history.is_empty()
    });
    // The process is read without its host, so no reading came between the changes asked for.
    let asked = hosts.asked(&other);
    let first = asked.iter().position(Option::is_some).expect("a change");
    assert_eq!(asked[first..first + 3], [Some(4); 3], "{asked:?}");

    assert_eq!(
        hosts.asked(&hung),
        [None],
        "one request is waiting, not many"
    );
    hosts.release.wait();

    // A sandbox that is not running is left out for a while, and is looked at again.
    assert_eq!(sized("c", 8), stopped);
    rounds_until(&machines, "the stopped one is found stopped", || {
        view(&stopped).problem.is_some()
    });
    for _ in 0..10 {
        round(&machines);
        thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(hosts.asked(&stopped), [None]);
    rounds_until(&machines, "it is looked at again", || {
        hosts.asked(&stopped).len() == 2
    });
}
