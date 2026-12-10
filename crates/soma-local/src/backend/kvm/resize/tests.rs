use soma_jail::CpuBurstMode;

use super::*;

#[test]
fn finished_leaves_are_swept_and_live_ones_and_other_names_are_kept() {
    let root = std::env::temp_dir().join(format!("soma-sweep-{}", std::process::id()));
    std::fs::create_dir_all(root.join("soma-aaa-live")).expect("finished leaf");
    std::fs::create_dir_all(root.join("soma-bbb-live")).expect("busy leaf");
    std::fs::write(root.join("soma-bbb-live").join("cgroup.procs"), "1\n").expect("member");
    std::fs::create_dir_all(root.join("other")).expect("other");
    sweep_finished_leaves(&root);
    assert!(
        !root.join("soma-aaa-live").exists(),
        "an empty leaf is removed"
    );
    assert!(
        root.join("soma-bbb-live").exists(),
        "a leaf with a member stays"
    );
    assert!(
        root.join("other").exists(),
        "a directory that is not a live leaf stays"
    );
    std::fs::remove_dir_all(&root).expect("clean up");
}

#[test]
fn a_machine_can_be_given_between_one_vcpu_and_the_count_it_booted_with() {
    assert_eq!(plan_cpu(4, 4, 2), CpuPlan::Apply);
    assert_eq!(plan_cpu(4, 2, 4), CpuPlan::Apply);
    assert_eq!(plan_cpu(4, 2, 2), CpuPlan::Same);
    assert_eq!(plan_cpu(4, 4, 5), CpuPlan::Reject("outside_booted_vcpus"));
    assert_eq!(plan_cpu(4, 4, 0), CpuPlan::Reject("outside_booted_vcpus"));
    assert_eq!(plan_cpu(1, 1, 1), CpuPlan::Same);
}

#[test]
fn applying_an_elastic_share_writes_proportional_weight_and_burst_quota() {
    let root = tempfile::tempdir().expect("cgroup root");
    let leaf_dir = root.path().join("soma-elastic");
    std::fs::create_dir(&leaf_dir).expect("leaf dir");
    std::fs::write(leaf_dir.join("cpu.max"), "800000 100000").expect("cpu.max");
    std::fs::write(leaf_dir.join("cpu.max.burst"), "800000").expect("cpu.max.burst");
    std::fs::write(leaf_dir.join("cpu.weight"), "100").expect("cpu.weight");

    let leaf = CgroupLeaf::open_existing(root.path(), "soma-elastic").expect("open");
    let elastic = CpuBurstMode::Elastic.plan(2, 8, 32);
    assert_eq!(apply_cpu_share(&leaf, elastic), Ok(()));
    assert_eq!(
        std::fs::read_to_string(leaf_dir.join("cpu.weight")).expect("weight"),
        "200"
    );
    assert_eq!(
        std::fs::read_to_string(leaf_dir.join("cpu.max")).expect("max"),
        "800000 100000"
    );
    assert_eq!(
        std::fs::read_to_string(leaf_dir.join("cpu.max.burst")).expect("burst"),
        "800000"
    );

    let strict = CpuBurstMode::Strict.plan(2, 8, 32);
    assert_eq!(apply_cpu_share(&leaf, strict), Ok(()));
    assert_eq!(
        std::fs::read_to_string(leaf_dir.join("cpu.weight")).expect("weight"),
        "200"
    );
    assert_eq!(
        std::fs::read_to_string(leaf_dir.join("cpu.max")).expect("max"),
        "200000 100000"
    );
    assert_eq!(
        std::fs::read_to_string(leaf_dir.join("cpu.max.burst")).expect("burst"),
        "200000"
    );
}

#[test]
fn dedicated_cpu_tier_disables_bursting_under_ratio_and_elastic_host_modes() {
    let shared_ratio = burst::plan_with_mode(CpuBurstMode::Ratio(4), 1, 8, 32, false);
    assert_eq!(shared_ratio.burst_vcpus, 4);
    assert_eq!(shared_ratio.cpu_weight, 100);

    let dedicated_ratio = burst::plan_with_mode(CpuBurstMode::Ratio(4), 1, 8, 32, true);
    assert_eq!(dedicated_ratio.burst_vcpus, 1);
    assert_eq!(dedicated_ratio.cpu_max.quota_us, 100_000);
    assert_eq!(dedicated_ratio.cpu_weight, 100);

    let dedicated_elastic = burst::plan_with_mode(CpuBurstMode::Elastic, 2, 8, 32, true);
    assert_eq!(dedicated_elastic.burst_vcpus, 2);
    assert_eq!(dedicated_elastic.cpu_max.quota_us, 200_000);
    assert_eq!(dedicated_elastic.cpu_weight, 200);
}
