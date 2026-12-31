use soma::InstanceId;

use super::{TurnAdmission, TurnUse, WindowClosers};
use crate::tenant::identify;

fn instance(index: usize) -> InstanceId {
    InstanceId::new(format!("{:032x}", index + 1)).expect("valid hex instance id")
}

/// The window sweep's closes are outside every tenant's share. With a fixed eight of them a
/// pool of eight was the sweep's alone, and a pool of sixteen was all held by the sweep and
/// one tenant.
#[test]
fn the_window_sweep_and_one_tenant_leave_a_sixteenth_of_the_pool() {
    for workers in 1..=1024_usize {
        let closers = WindowClosers::for_workers(workers);
        assert!(closers.per_tenant >= 1 && closers.per_tenant <= closers.at_once);
        assert!(closers.at_once <= (workers / 16).max(1), "{workers}");
        assert!(closers.at_once <= 8, "{workers}");
        let turns = TurnAdmission::for_workers(workers);
        assert_eq!(turns.stops_per_tenant, (workers / 16).max(1), "{workers}");
        assert_eq!(turns.destroys_per_tenant, (workers / 4).max(1), "{workers}");
        assert!(turns.per_tenant >= 1, "{workers}");
        if workers < 16 {
            continue;
        }
        assert_eq!(turns.window_closers(), closers);
        let held =
            turns.per_tenant + turns.stops_per_tenant + turns.destroys_per_tenant + closers.at_once;
        assert!(held <= workers - workers / 16, "{workers}: {held}");
        let held = held + turns.reapers().at_once;
        assert!(held < workers || workers < 32, "{workers}: {held}");
    }
    let default = TurnAdmission::default();
    assert_eq!(
        (
            default.per_tenant,
            default.stops_per_tenant,
            default.destroys_per_tenant,
        ),
        (288, 32, 128),
    );
    let closers = default.window_closers();
    assert_eq!((closers.at_once, closers.per_tenant), (8, 2));
    assert_eq!(default.reapers(), closers);

    let large = TurnAdmission::for_workers(1024);
    assert_eq!(
        (
            large.per_tenant,
            large.stops_per_tenant,
            large.destroys_per_tenant,
        ),
        (576, 64, 256),
    );
}

/// A 512-worker runner admits 128 concurrent destroys for one tenant (covering 100-box and
/// 250-box burst teardowns across two runners with zero refusals) while still bounding stops,
/// per-sandbox destroy concurrency, and leaving headroom for other tenants and sweeps.
#[test]
fn burst_destroys_admit_128_at_512_workers_while_bounding_stops_and_preserving_headroom() {
    let turns = TurnAdmission::for_workers(512);
    let acme = identify(Some("acme")).expect("valid tenant");
    let globex = identify(Some("globex")).expect("valid tenant");

    let mut destroys = Vec::with_capacity(128);
    for idx in 0..128 {
        let permit = turns
            .try_admit(&acme, &instance(idx), TurnUse::Destroy)
            .unwrap_or_else(|err| panic!("destroy {idx} refused: {err:?}"));
        destroys.push(permit);
    }

    let overflow_destroy = turns
        .try_admit(&acme, &instance(128), TurnUse::Destroy)
        .expect_err("129th concurrent destroy for one tenant must be refused");
    assert_eq!(overflow_destroy.status(), 503);
    assert_eq!(overflow_destroy.body().code, "runtime_busy");

    // Stops keep their tighter 1/16 bound (32 at 512 workers) and do not eat into destroys.
    let mut stops = Vec::with_capacity(32);
    for idx in 1_000..1_032 {
        let permit = turns
            .try_admit(&acme, &instance(idx), TurnUse::Stop)
            .unwrap_or_else(|err| panic!("stop {idx} refused: {err:?}"));
        stops.push(permit);
    }
    let overflow_stop = turns
        .try_admit(&acme, &instance(1_032), TurnUse::Stop)
        .expect_err("33rd concurrent stop for one tenant must be refused");
    assert_eq!(overflow_stop.status(), 503);
    assert_eq!(overflow_stop.body().code, "runtime_busy");

    // Regular work keeps its 9/16 bound (288 at 512 workers) alongside destroys and stops.
    let mut work = Vec::with_capacity(288);
    for idx in 2_000..2_288 {
        let permit = turns
            .try_admit(&acme, &instance(idx), TurnUse::Work)
            .unwrap_or_else(|err| panic!("work {idx} refused: {err:?}"));
        work.push(permit);
    }
    let overflow_work = turns
        .try_admit(&acme, &instance(2_288), TurnUse::Work)
        .expect_err("289th concurrent work call for one tenant must be refused");
    assert_eq!(overflow_work.status(), 503);
    assert_eq!(overflow_work.body().code, "runtime_busy");

    // One tenant saturated across all three buckets plus sweeps still leaves 48 facades free.
    let total_reserved = destroys.len()
        + stops.len()
        + work.len()
        + turns.window_closers().at_once
        + turns.reapers().at_once;
    assert_eq!(total_reserved, 464);
    assert!(total_reserved < 512);

    // Another tenant is still admitted across destroys, stops, and work.
    assert!(
        turns
            .try_admit(&globex, &instance(3_000), TurnUse::Destroy)
            .is_ok()
    );
    assert!(
        turns
            .try_admit(&globex, &instance(3_001), TurnUse::Stop)
            .is_ok()
    );
    assert!(
        turns
            .try_admit(&globex, &instance(3_002), TurnUse::Work)
            .is_ok()
    );

    // Dropping a destroy permit returns the place immediately, and per-sandbox cap stays 2.
    destroys.pop();
    let reused = turns
        .try_admit(&acme, &instance(0), TurnUse::Destroy)
        .expect("second concurrent destroy on same sandbox is admitted");
    let third_on_same = turns
        .try_admit(&acme, &instance(0), TurnUse::Destroy)
        .expect_err("third concurrent destroy on same sandbox must be refused");
    assert_eq!(third_on_same.status(), 429);
    assert_eq!(third_on_same.body().code, "sandbox_busy");
    drop((reused, destroys, stops, work));
}
