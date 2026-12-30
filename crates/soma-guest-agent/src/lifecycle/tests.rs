use super::*;

#[test]
fn a_guest_nobody_asks_anything_outlives_every_host() {
    assert!(REQUEST_WAIT > Duration::from_hours(24 * 365 * 10));
    assert!(Instant::now().checked_add(REQUEST_WAIT).is_some());
}

#[test]
fn budgets_are_failure_ceilings_not_latency_targets() {
    assert_eq!(PREPARE_CEILING, Duration::from_hours(24));
    assert_eq!(DELIVERY_GRACE, Duration::from_secs(5));
    assert!(DELIVERY_GRACE < soma_guest::EXECUTE_DELIVERY_GRACE);
    assert!(REPORT_BUDGET <= Duration::from_secs(5));
    assert!(OUTCOME_BUDGET <= Duration::from_secs(5));
    assert!(TERMINAL_BUDGET <= Duration::from_secs(5));
}
