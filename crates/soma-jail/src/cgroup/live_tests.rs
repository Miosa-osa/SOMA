use super::*;

fn leaf() -> (tempfile::TempDir, CgroupLeaf) {
    let root = tempfile::tempdir().expect("root");
    fs::create_dir(root.path().join("soma-x")).expect("leaf");
    fs::write(root.path().join("soma-x/cpu.max"), "100000 100000").expect("seed");
    fs::write(root.path().join("soma-x/cpu.weight"), "100").expect("seed weight");
    let leaf = CgroupLeaf::open_existing(root.path(), "soma-x").expect("open");
    (root, leaf)
}

#[test]
fn a_cpu_change_is_written_and_read_back() {
    let (_root, leaf) = leaf();
    let applied = leaf
        .set_cpu_max(CpuMax {
            quota_us: 50_000,
            period_us: 100_000,
        })
        .expect("set");
    assert_eq!(applied.quota_us, 50_000);
    assert_eq!(leaf.cpu_max().expect("read"), applied);
}

#[test]
fn a_cpu_weight_change_is_written_and_read_back() {
    let (root, leaf) = leaf();
    assert_eq!(leaf.set_cpu_weight(200).expect("set weight"), 200);
    assert_eq!(leaf.cpu_weight().expect("read weight"), 200);
    assert_eq!(
        fs::read_to_string(root.path().join("soma-x/cpu.weight")).expect("file"),
        "200"
    );
    assert_eq!(leaf.set_cpu_weight(800).expect("raise weight"), 800);
    for invalid in [0, 10_001] {
        assert!(leaf.set_cpu_weight(invalid).is_err());
    }
    assert_eq!(
        leaf.cpu_weight().expect("kept weight"),
        800,
        "a refused weight must not be written"
    );
}

#[test]
fn cpu_max_burst_tracks_quota_changes_when_present() {
    let (root, leaf) = leaf();
    let burst_path = root.path().join("soma-x/cpu.max.burst");
    fs::write(&burst_path, "400000").expect("seed burst");
    let lowered = leaf
        .set_cpu_max(CpuMax {
            quota_us: 100_000,
            period_us: 100_000,
        })
        .expect("lower");
    assert_eq!(lowered.quota_us, 100_000);
    assert_eq!(
        fs::read_to_string(&burst_path).expect("read burst"),
        "100000"
    );
    let raised = leaf
        .set_cpu_max(CpuMax {
            quota_us: 200_000,
            period_us: 100_000,
        })
        .expect("raise");
    assert_eq!(raised.quota_us, 200_000);
    assert_eq!(
        fs::read_to_string(&burst_path).expect("read burst"),
        "200000"
    );
    assert_eq!(
        leaf.set_cpu_max_burst(150_000).expect("set burst"),
        Some(150_000)
    );
    assert_eq!(
        fs::read_to_string(&burst_path).expect("read explicit burst"),
        "150000"
    );
    fs::remove_file(&burst_path).expect("remove burst");
    assert_eq!(
        leaf.set_cpu_max_burst(150_000).expect("absent burst ok"),
        None
    );
}

#[test]
fn a_quota_or_period_the_kernel_would_refuse_never_reaches_it() {
    let (root, leaf) = leaf();
    for (quota_us, period_us) in [(0, 100_000), (999, 100_000), (50_000, 999), (1, 2_000_000)] {
        assert!(
            leaf.set_cpu_max(CpuMax {
                quota_us,
                period_us
            })
            .is_err()
        );
    }
    let kept = fs::read_to_string(root.path().join("soma-x/cpu.max")).expect("file");
    assert_eq!(
        kept, "100000 100000",
        "a refused change must not be written"
    );
}

#[test]
fn a_leaf_without_a_cpu_file_is_a_read_failure_not_a_panic() {
    let root = tempfile::tempdir().expect("root");
    fs::create_dir(root.path().join("soma-y")).expect("leaf");
    let leaf = CgroupLeaf::open_existing(root.path(), "soma-y").expect("open");
    assert!(leaf.cpu_max().is_err());
    assert!(leaf.cpu_weight().is_err());
}

fn memory_leaf(memory: &str, current: &str) -> (tempfile::TempDir, CgroupLeaf) {
    let root = tempfile::tempdir().expect("root");
    fs::create_dir(root.path().join("soma-m")).expect("leaf");
    fs::write(root.path().join("soma-m/memory.max"), memory).expect("memory.max");
    fs::write(root.path().join("soma-m/memory.current"), current).expect("memory.current");
    let leaf = CgroupLeaf::open_existing(root.path(), "soma-m").expect("open");
    (root, leaf)
}

#[test]
fn memory_is_raised_before_a_plug_and_lowered_only_after_an_unplug() {
    let (root, leaf) = memory_leaf("2000", "1500");
    assert_eq!(leaf.raise_memory_max(4000), Ok(4000));
    assert_eq!(
        leaf.raise_memory_max(3000),
        Err(CgroupError::InvalidResize("raise would lower memory.max"))
    );
    assert_eq!(
        leaf.lower_memory_max(5000),
        Err(CgroupError::InvalidResize("lower would raise memory.max"))
    );
    assert_eq!(
        leaf.lower_memory_max(1000),
        Err(CgroupError::InvalidResize(
            "memory.max would sit below memory.current"
        )),
        "a limit under the live usage must be refused, not written"
    );
    assert_eq!(
        fs::read_to_string(root.path().join("soma-m/memory.max")).expect("read"),
        "4000"
    );
    fs::write(root.path().join("soma-m/memory.current"), "800").expect("unplugged");
    assert_eq!(leaf.lower_memory_max(1000), Ok(1000));
}

#[test]
fn cpuset_cpus_writes_when_present_and_degrades_cleanly_when_absent() {
    let (root, leaf) = leaf();
    // Absent `cpuset.cpus` (controller not delegated) returns Ok(None) without failing.
    assert_eq!(leaf.set_cpuset_cpus("0-7,16-23"), Ok(None));

    // Delegated `cpuset.cpus` writes and reads back.
    let cpuset_path = root.path().join("soma-x/cpuset.cpus");
    fs::write(&cpuset_path, "").expect("seed cpuset");
    assert_eq!(
        leaf.set_cpuset_cpus("0-7,16-23"),
        Ok(Some("0-7,16-23".to_owned()))
    );
    assert_eq!(fs::read_to_string(&cpuset_path).expect("read"), "0-7,16-23");
    assert_eq!(
        leaf.set_cpuset_cpus("8-15,24-31"),
        Ok(Some("8-15,24-31".to_owned()))
    );

    // Invalid CPU lists are refused before writing.
    for invalid in ["", "7-0", "0-7\n", "abc", "0,,1"] {
        assert!(leaf.set_cpuset_cpus(invalid).is_err(), "{invalid:?}");
    }
    assert_eq!(
        fs::read_to_string(&cpuset_path).expect("kept"),
        "8-15,24-31"
    );
}
