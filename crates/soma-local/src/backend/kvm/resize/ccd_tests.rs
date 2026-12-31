//! Unit tests for AMD 9950X dual-CCD discovery, round-robin pinning, and opt-out behavior.

use std::{fs, path::Path, sync::atomic::AtomicUsize};

use super::{CcdDomain, CcdPinMode, discover_domains_in, parse_cpu_list, select_from};

fn write_shared_list(root: &Path, cpu: u16, list: &str) {
    let dir = root.join(format!("cpu{cpu}/cache/index3"));
    fs::create_dir_all(&dir).expect("create cache dir");
    fs::write(dir.join("shared_cpu_list"), format!("{list}\n")).expect("write shared_cpu_list");
}

fn synthetic_9950x(root: &Path) {
    for cpu in (0..=7).chain(16..=23) {
        write_shared_list(root, cpu, "0-7,16-23");
    }
    for cpu in (8..=15).chain(24..=31) {
        write_shared_list(root, cpu, "8-15,24-31");
    }
    // Non-CPU entries such as `cpufreq` or `cpuidle` must be ignored.
    fs::create_dir_all(root.join("cpufreq")).expect("cpufreq dir");
}

#[test]
fn discovers_dual_ccd_topology_for_amd_9950x_in_deterministic_order() {
    let dir = tempfile::tempdir().expect("tempdir");
    synthetic_9950x(dir.path());

    let domains = discover_domains_in(dir.path(), None);
    assert_eq!(
        domains,
        vec![
            CcdDomain {
                cpus: "0-7,16-23".to_owned(),
                thread_count: 16,
            },
            CcdDomain {
                cpus: "8-15,24-31".to_owned(),
                thread_count: 16,
            },
        ]
    );

    // If a container restricts allowed CPUs to CCD 0 only, CCD 1 is excluded -> 1 domain -> no pin.
    let ccd0_only = parse_cpu_list("0-7,16-23").expect("ccd0");
    let restricted = discover_domains_in(dir.path(), Some(&ccd0_only));
    assert_eq!(restricted.len(), 1);
    let counter = AtomicUsize::new(0);
    assert_eq!(
        select_from(CcdPinMode::Auto, &restricted, &counter, 8),
        None
    );
}

#[test]
fn round_robin_pins_up_to_16_vcpus_per_ccd_and_skips_wider_or_disabled() {
    let domains = vec![
        CcdDomain {
            cpus: "0-7,16-23".to_owned(),
            thread_count: 16,
        },
        CcdDomain {
            cpus: "8-15,24-31".to_owned(),
            thread_count: 16,
        },
    ];
    let counter = AtomicUsize::new(0);

    // 1, 2, 8, and 16 vCPU shapes alternate cleanly across CCD 0 and CCD 1.
    assert_eq!(
        select_from(CcdPinMode::Auto, &domains, &counter, 1).as_deref(),
        Some("0-7,16-23")
    );
    assert_eq!(
        select_from(CcdPinMode::Auto, &domains, &counter, 8).as_deref(),
        Some("8-15,24-31")
    );
    assert_eq!(
        select_from(CcdPinMode::Auto, &domains, &counter, 16).as_deref(),
        Some("0-7,16-23")
    );
    assert_eq!(
        select_from(CcdPinMode::Auto, &domains, &counter, 16).as_deref(),
        Some("8-15,24-31")
    );

    // A VM wider than one CCD (e.g. 24 vCPUs on 16-thread CCDs) is left unpinned.
    assert_eq!(select_from(CcdPinMode::Auto, &domains, &counter, 24), None);

    // Explicit `off` disables pinning regardless of topology.
    assert_eq!(select_from(CcdPinMode::Off, &domains, &counter, 8), None);
}

#[test]
fn single_ccd_host_is_an_automatic_noop() {
    let dir = tempfile::tempdir().expect("tempdir");
    for cpu in 0..16 {
        write_shared_list(dir.path(), cpu, "0-15");
    }
    let domains = discover_domains_in(dir.path(), None);
    assert_eq!(domains.len(), 1);
    let counter = AtomicUsize::new(0);
    assert_eq!(select_from(CcdPinMode::Auto, &domains, &counter, 8), None);
}

#[test]
fn mode_parser_handles_documented_values() {
    for on in ["", "auto", " AUTO ", "on", "true", "1"] {
        assert_eq!(CcdPinMode::parse(on), Some(CcdPinMode::Auto), "{on:?}");
    }
    for off in ["off", " OFF ", "false", "0", "none"] {
        assert_eq!(CcdPinMode::parse(off), Some(CcdPinMode::Off), "{off:?}");
    }
    assert_eq!(CcdPinMode::parse("invalid"), None);
    assert_eq!(parse_cpu_list(""), None);
    assert_eq!(parse_cpu_list("7-0"), None);
    assert_eq!(parse_cpu_list("0-7,16-23").map(|v| v.len()), Some(16));
}
