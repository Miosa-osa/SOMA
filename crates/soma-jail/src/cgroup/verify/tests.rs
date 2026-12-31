use std::fs;

use super::*;

const LIMITS: CgroupLimits = CgroupLimits {
    memory_max_bytes: 8 * PAGE,
    cpu_max: CpuMax {
        quota_us: 200_000,
        period_us: 100_000,
    },
    cpu_max_burst_us: Some(150_000),
    cpu_weight: Some(200),
    cpuset_cpus: None,
    pids_max: 64,
    io_max: None,
};

const FILES: [&str; 7] = [
    "memory.max",
    "memory.swap.max",
    "memory.oom.group",
    "cpu.max",
    "cpu.max.burst",
    "cpu.weight",
    "pids.max",
];

/// A directory with the interface files a kernel puts into a leaf.
fn leaf() -> (tempfile::TempDir, CgroupLeaf) {
    let root = tempfile::tempdir().expect("root");
    fs::create_dir(root.path().join("leaf")).expect("leaf");
    for file in FILES {
        fs::write(root.path().join("leaf").join(file), "").expect("interface file");
    }
    let leaf = CgroupLeaf::open_existing(root.path(), "leaf").expect("open");
    (root, leaf)
}

#[test]
fn a_limit_that_reads_back_differently_is_refused() {
    let (root, leaf) = leaf();
    leaf.write_limits(&LIMITS).expect("every limit is held");

    // Two names of one file, so that what is written last is what both read back.
    let burst = root.path().join("leaf/cpu.max.burst");
    fs::remove_file(&burst).expect("removed");
    fs::hard_link(root.path().join("leaf/pids.max"), &burst).expect("linked");
    assert_eq!(
        leaf.write_limits(&LIMITS).err(),
        Some(CgroupError::Readback {
            file: "cpu.max.burst",
            expected: "150000".to_owned(),
            found: "64".to_owned(),
        })
    );
}

#[test]
fn an_optional_limit_the_kernel_has_no_file_for_is_named_and_a_required_one_is_an_error() {
    let (root, leaf) = leaf();
    assert_eq!(leaf.write_limits(&LIMITS), Ok(Vec::new()));

    fs::remove_file(root.path().join("leaf/cpu.max.burst")).expect("removed");
    assert_eq!(leaf.write_limits(&LIMITS), Ok(vec!["cpu.max.burst"]));

    fs::remove_file(root.path().join("leaf/pids.max")).expect("removed");
    assert!(leaf.write_limits(&LIMITS).is_err());
}

#[test]
fn a_memory_limit_held_in_whole_pages_is_the_limit_asked_for() {
    let (_root, leaf) = leaf();
    leaf.write_limits(&LIMITS).expect("written");
    let asked = |memory_max_bytes| {
        leaf.verify(&CgroupLimits {
            memory_max_bytes,
            ..LIMITS.clone()
        })
    };
    assert!(asked(8 * PAGE + 1).is_ok());
    assert!(asked(9 * PAGE).is_err());
}

#[test]
fn cpuset_is_verified_when_present_and_skipped_cleanly_when_undelegated() {
    let (root, leaf) = leaf();
    let pinned = CgroupLimits {
        cpuset_cpus: Some("0-7,16-23".to_owned()),
        ..LIMITS.clone()
    };
    // Without cpuset delegated (no `cpuset.cpus` file), launch never fails and reports skipped.
    assert_eq!(leaf.write_limits(&pinned), Ok(vec!["cpuset.cpus"]));

    // With cpuset delegated, `cpuset.cpus` is written and verified on readback.
    let cpuset_path = root.path().join("leaf/cpuset.cpus");
    fs::write(&cpuset_path, "").expect("cpuset file");
    assert_eq!(leaf.write_limits(&pinned), Ok(Vec::new()));
    assert_eq!(fs::read_to_string(&cpuset_path).expect("read"), "0-7,16-23");
}
