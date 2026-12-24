use super::*;

const POLICY: Policy = Policy {
    min_cpu: 2,
    max_cpu: 16,
    min_memory_mb: 4096,
    max_memory_mb: 32768,
};

fn sample(cpu_used: f64, cpu_limit: u16, used: u64, total: u64) -> Sample {
    Sample {
        cpu_used,
        cpu_limit,
        memory_used_mb: used,
        memory_total_mb: total,
    }
}

#[test]
fn a_busy_sandbox_doubles_its_processors_at_once() {
    let mut calm = Calm::default();
    assert_eq!(cpu(&POLICY, &sample(1.9, 2, 0, 4096), &mut calm), Some(4));
    assert_eq!(cpu(&POLICY, &sample(15.0, 16, 0, 4096), &mut calm), None);
    assert_eq!(
        cpu(&POLICY, &sample(11.0, 12, 0, 4096), &mut calm),
        Some(16)
    );
}

#[test]
fn a_bursting_sandbox_ramps_straight_to_its_observed_demand() {
    let mut calm = Calm::default();
    // Under elastic CPU bursting, a 2-vCPU sandbox can report >4 cores used on its first reading.
    assert_eq!(cpu(&POLICY, &sample(7.4, 2, 0, 4096), &mut calm), Some(8));
    assert_eq!(cpu(&POLICY, &sample(14.2, 2, 0, 4096), &mut calm), Some(15));
    assert_eq!(cpu(&POLICY, &sample(20.0, 2, 0, 4096), &mut calm), Some(16));
}

#[test]
fn processors_shrink_only_after_a_calm_run() {
    let mut calm = Calm::default();
    for _ in 0..CALM_READINGS - 1 {
        assert_eq!(cpu(&POLICY, &sample(0.2, 8, 0, 4096), &mut calm), None);
    }
    assert_eq!(cpu(&POLICY, &sample(0.2, 8, 0, 4096), &mut calm), Some(4));
    // A busy reading in between starts the count again.
    let mut calm = Calm {
        cpu: 4,
        ..Calm::default()
    };
    assert_eq!(cpu(&POLICY, &sample(4.0, 8, 0, 4096), &mut calm), None);
    assert_eq!(calm.cpu, 0);
}

#[test]
fn memory_grows_when_the_guest_is_short_and_never_past_the_ceiling() {
    let mut calm = Calm {
        baseline_mb: Some(0),
        ..Calm::default()
    };
    assert_eq!(
        memory(&POLICY, &sample(0.0, 2, 3600, 4096), &mut calm),
        Some(6144)
    );
    calm.baseline_mb = Some(0);
    assert_eq!(
        memory(&POLICY, &sample(0.0, 2, 30000, 32768), &mut calm),
        None
    );
    calm.baseline_mb = Some(0);
    assert_eq!(
        memory(&POLICY, &sample(0.0, 2, 27000, 30720), &mut calm),
        Some(32768)
    );
}

#[test]
fn memory_shrinks_after_a_calm_run_to_what_is_used_with_room() {
    let mut calm = Calm::default();
    for _ in 0..CALM_READINGS - 1 {
        assert_eq!(
            memory(&POLICY, &sample(0.0, 2, 2000, 16384), &mut calm),
            None
        );
    }
    assert_eq!(
        memory(&POLICY, &sample(0.0, 2, 2000, 16384), &mut calm),
        Some(4096)
    );
}

#[test]
fn memory_that_stays_high_but_does_not_rise_never_grows() {
    // Host readings keep every page ever touched: a full but steady guest at rest is not short.
    let mut calm = Calm::default();
    for _ in 0..40 {
        assert_ne!(
            memory(&POLICY, &sample(0.1, 2, 4000, 4096), &mut calm).map(|mb| mb > 4096),
            Some(true)
        );
    }
    assert_eq!(
        memory(&POLICY, &sample(0.1, 2, 4200, 4096), &mut calm),
        None,
        "a rise of under half a block is noise"
    );
    // Nor is one at work that has room left for a rise to show.
    for _ in 0..40 {
        assert_eq!(
            memory(&POLICY, &sample(1.5, 2, 3700, 4096), &mut calm),
            None
        );
    }
}

/// A machine as the host sees it: its guest never gives a page it touched back, except with the
/// block that is unplugged.
struct Machine {
    total: u64,
    touched: u64,
    calm: Calm,
}

impl Machine {
    /// `readings` in a row with the guest needing `need` and keeping `cpu` processors busy.
    fn runs(&mut self, readings: u32, need: u64, cpu: f64) {
        let size = |memory_mb| Size {
            cpu_limit: 4,
            booted_cpu: 4,
            memory_mb,
            booted_mb: 4096,
            ceiling_mb: 32768,
        };
        for _ in 0..readings {
            self.touched = self.touched.max(need).min(self.total);
            let sample = sample(cpu, 4, self.touched, self.total);
            let policy = Policy {
                min_cpu: 4,
                ..POLICY
            };
            if let (_, Some(next)) = next(&policy, &size(self.total), &sample, &mut self.calm) {
                self.total = next;
            }
        }
    }
}

#[test]
fn a_guest_that_was_shrunk_until_it_was_full_grows_for_its_next_build() {
    let mut machine = Machine {
        total: 4096,
        touched: 500,
        calm: Calm::default(),
    };
    machine.runs(2, 1000, 1.0);
    machine.runs(40, 12000, 1.0);
    assert!(machine.total >= 12000, "{}", machine.total);
    machine.runs(400, 800, 0.05);
    assert_eq!((machine.total, machine.touched), (4096, 4096));

    machine.runs(20, 12000, 1.0);
    assert!(machine.total >= 12000, "{}", machine.total);
}

#[test]
fn a_full_guest_at_work_that_needs_no_more_is_grown_one_step_and_no_further() {
    let mut machine = Machine {
        total: 4096,
        touched: 4096,
        calm: Calm::default(),
    };
    machine.runs(1000, 4096, 1.0);
    assert_eq!(machine.total, 5120);

    // One whose guest plugs nothing is not asked at every reading.
    let mut calm = Calm::default();
    let asked = (0..REFUSED_READINGS)
        .filter(|_| memory(&POLICY, &sample(1.0, 4, 4096, 4096), &mut calm).is_some())
        .count();
    assert_eq!(asked, 1);
}

#[test]
fn a_range_that_ends_between_two_blocks_is_served_up_to_the_last_whole_one() {
    let policy = Policy {
        min_cpu: 1,
        max_cpu: 9,
        min_memory_mb: 2047,
        max_memory_mb: 5001,
    };
    let size = Size {
        cpu_limit: 4,
        booted_cpu: 4,
        memory_mb: 2048,
        booted_mb: 1025,
        ceiling_mb: 8193,
    };
    let mut calm = Calm {
        baseline_mb: Some(0),
        ..Calm::default()
    };
    let full = sample(3.0, 4, 4000, 4097);
    assert_eq!(next(&policy, &size, &full, &mut calm).1, Some(5001));
    let policy = Policy {
        max_memory_mb: 5000,
        ..policy
    };
    calm.baseline_mb = Some(0);
    assert_eq!(next(&policy, &size, &full, &mut calm), (None, Some(4999)));
    // There it stays, and nothing is asked for again.
    let full = sample(3.0, 4, 4990, 4999);
    assert_eq!(next(&policy, &size, &full, &mut calm), (None, None));
}

#[test]
fn an_idle_sandbox_steps_its_memory_down_a_quarter_at_a_time() {
    let mut calm = Calm::default();
    let mut asked = None;
    for _ in 0..CALM_READINGS {
        asked = memory(&POLICY, &sample(0.1, 2, 12000, 16384), &mut calm);
    }
    assert_eq!(asked, Some(12288));
    // The guest gave the blocks back: the next run steps again.
    let mut asked = None;
    for _ in 0..CALM_READINGS {
        asked = memory(&POLICY, &sample(0.1, 2, 9000, 12288), &mut calm);
    }
    assert_eq!(asked, Some(9216));
    // Never below the floor.
    let mut asked = None;
    for _ in 0..CALM_READINGS {
        asked = memory(&POLICY, &sample(0.1, 2, 4000, 4608), &mut calm);
    }
    assert_eq!(asked, Some(4096));
}

#[test]
fn a_guest_that_gives_nothing_back_is_asked_again_only_after_a_wait() {
    let mut calm = Calm::default();
    for _ in 0..CALM_READINGS {
        memory(&POLICY, &sample(0.1, 2, 7000, 8192), &mut calm);
    }
    // Still 8192: refused, and not asked again for a while.
    for _ in 0..REFUSED_READINGS {
        assert_eq!(
            memory(&POLICY, &sample(0.1, 2, 7000, 8192), &mut calm),
            None
        );
    }
    // The wait ran out: the next calm run asks again.
    let mut asked = None;
    for _ in 0..CALM_READINGS {
        asked = memory(&POLICY, &sample(0.1, 2, 7000, 8192), &mut calm);
    }
    assert_eq!(asked, Some(6144));
    // A fall in use ends the wait at once.
    memory(&POLICY, &sample(0.1, 2, 7000, 8192), &mut calm);
    assert!(calm.refused > 0);
    memory(&POLICY, &sample(0.1, 2, 6000, 8192), &mut calm);
    assert_eq!(calm.refused, 0);
}

#[test]
fn a_size_outside_the_policy_is_brought_back() {
    let mut calm = Calm::default();
    assert_eq!(cpu(&POLICY, &sample(0.5, 1, 0, 4096), &mut calm), Some(2));
    assert_eq!(cpu(&POLICY, &sample(0.5, 24, 0, 4096), &mut calm), Some(16));
}
