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
    let shared_ratio =
        burst::plan_with_mode(CpuBurstMode::Ratio(4), 1, 8, 32, soma::CpuTier::Shared);
    assert_eq!(shared_ratio.burst_vcpus, 4);
    assert_eq!(shared_ratio.cpu_weight, 100);

    let dedicated_ratio =
        burst::plan_with_mode(CpuBurstMode::Ratio(4), 1, 8, 32, soma::CpuTier::Dedicated);
    assert_eq!(dedicated_ratio.burst_vcpus, 1);
    assert_eq!(dedicated_ratio.cpu_max.quota_us, 100_000);
    assert_eq!(dedicated_ratio.cpu_weight, 100);

    let dedicated_elastic =
        burst::plan_with_mode(CpuBurstMode::Elastic, 2, 8, 32, soma::CpuTier::Dedicated);
    assert_eq!(dedicated_elastic.burst_vcpus, 2);
    assert_eq!(dedicated_elastic.cpu_max.quota_us, 200_000);
    assert_eq!(dedicated_elastic.cpu_weight, 200);
}

fn jailed_backend_with_pid(
    instance: &InstanceId,
    worker_pid: Option<i32>,
) -> (KvmBackend, std::thread::JoinHandle<()>) {
    use soma::{EffectiveNetwork, GenerationId, ObservationUnavailable};
    use soma_jail::ControlSocket;
    use soma_kvm::{MachineContract, snapshot::Digest};
    use soma_vmm::{control::Reply, sandbox::CheckpointSource};

    let (supervisor, far) = ControlSocket::pair().expect("control socket pair");
    let worker = std::thread::spawn(move || {
        let socket = ControlSocket::adopt(far);
        if socket
            .receive(
                soma_vmm::control::MAX_REQUEST_BYTES,
                std::time::Duration::from_secs(5),
            )
            .is_ok()
        {
            let _ = socket.send(&Reply::Rejected("no_device").encode());
        }
    });
    let mut backend =
        KvmBackend::with_role(super::super::host::Role::MachineHost).expect("machine host backend");
    backend.live = Some(super::super::lifecycle::Live {
        instance: instance.clone(),
        held: Held::Jailed(Box::new(super::super::jailed::Jailed::for_test_with_pid(
            supervisor, worker_pid,
        ))),
        workspace_offline: None,
        extra_volume_slots: 0,
        extra_volumes: [None; 4],
        paused: false,
        generation: GenerationId::new(format!("sha256:{}", "3".repeat(64))).expect("gen"),
        checkpoint_source: CheckpointSource {
            instance_id: [2; 16],
            candidate_id: [3; 32],
            root_digest: Digest::from_bytes([4; 32]),
            contract: MachineContract::V1,
            has_overlay: false,
            has_volume: false,
        },
        egress: super::super::network::Egress::Declined,
        network: EffectiveNetwork::unavailable(ObservationUnavailable::NotVerified),
        vcpus: 4,
        cpu_limit: 2,
        cpu_tier: soma::CpuTier::Shared,
        memory_mib: 1024,
        given_mib: 1024,
        windowed: false,
    });
    (backend, worker)
}

#[test]
fn resize_resident_reports_jailed_worker_pid_and_falls_back_to_self_when_absent() {
    let instance = InstanceId::new("0123456789abcdef0123456789abcdef").expect("instance");
    let jailed_pid = if std::process::id() == 4242 {
        4243
    } else {
        4242
    };

    let (mut jailed_backend, worker) = jailed_backend_with_pid(&instance, Some(jailed_pid));
    let jailed_outcome = jailed_backend
        .resize_resident(&instance, ResizeRequest::default())
        .expect("jailed resize reports status");
    worker.join().expect("worker thread");
    assert_eq!(
        jailed_outcome.host_pid,
        u32::try_from(jailed_pid).expect("positive pid"),
        "jailed machines must report the jailed soma-vmm PID rather than the supervisor PID"
    );

    let (mut unjailed_backend, worker) = jailed_backend_with_pid(&instance, None);
    let fallback_outcome = unjailed_backend
        .resize_resident(&instance, ResizeRequest::default())
        .expect("fallback resize reports status");
    worker.join().expect("worker thread");
    assert_eq!(
        fallback_outcome.host_pid,
        std::process::id(),
        "when no jailed worker PID exists, resize reports the resident process PID"
    );
    assert_eq!(super::super::held::host_pid_for(Some(4242), 999), 4242);
    assert_eq!(super::super::held::host_pid_for(None, 999), 999);
    assert_eq!(super::super::held::host_pid_for(Some(0), 999), 999);
    assert_eq!(super::super::held::host_pid_for(Some(-1), 999), 999);
}

#[test]
fn eco_cpu_tier_pins_cgroup_weight_to_50_while_preserving_host_burst_mode() {
    let eco_one = burst::plan_with_mode(CpuBurstMode::Elastic, 1, 8, 32, soma::CpuTier::Eco);
    assert_eq!(eco_one.burst_vcpus, 8);
    assert_eq!(eco_one.cpu_max.quota_us, 800_000);
    assert_eq!(eco_one.cpu_weight, soma_jail::CPU_WEIGHT_ECO);
    assert_eq!(eco_one.cpu_weight, 50);

    let eco_eight = burst::plan_with_mode(CpuBurstMode::Elastic, 8, 8, 32, soma::CpuTier::Eco);
    assert_eq!(eco_eight.burst_vcpus, 8);
    assert_eq!(eco_eight.cpu_weight, 50);

    let eco_ratio = burst::plan_with_mode(CpuBurstMode::Ratio(4), 1, 8, 32, soma::CpuTier::Eco);
    assert_eq!(eco_ratio.burst_vcpus, 4);
    assert_eq!(eco_ratio.cpu_weight, 50);

    let eco_strict = burst::plan_with_mode(CpuBurstMode::Strict, 4, 8, 32, soma::CpuTier::Eco);
    assert_eq!(eco_strict.burst_vcpus, 4);
    assert_eq!(eco_strict.cpu_weight, 50);

    // Jail cgroup limits built for eco carry cpu_weight = Some(50), while shared and dedicated
    // preserve proportional 100 * vcpus weights.
    let eco_limits = crate::backend::kvm::jailed::cgroup_limits(1024, eco_eight);
    assert_eq!(eco_limits.cpu_weight, Some(50));

    let shared_eight =
        burst::plan_with_mode(CpuBurstMode::Elastic, 8, 8, 32, soma::CpuTier::Shared);
    let shared_limits = crate::backend::kvm::jailed::cgroup_limits(1024, shared_eight);
    assert_eq!(shared_limits.cpu_weight, Some(800));

    let dedicated_two =
        burst::plan_with_mode(CpuBurstMode::Elastic, 2, 8, 32, soma::CpuTier::Dedicated);
    let dedicated_limits = crate::backend::kvm::jailed::cgroup_limits(1024, dedicated_two);
    assert_eq!(dedicated_limits.cpu_weight, Some(200));
}

#[test]
fn resizing_an_eco_sandbox_keeps_cpu_weight_at_50() {
    let root = tempfile::tempdir().expect("cgroup root");
    let leaf_dir = root.path().join("soma-eco");
    std::fs::create_dir(&leaf_dir).expect("leaf dir");
    std::fs::write(leaf_dir.join("cpu.max"), "800000 100000").expect("cpu.max");
    std::fs::write(leaf_dir.join("cpu.max.burst"), "800000").expect("cpu.max.burst");
    std::fs::write(leaf_dir.join("cpu.weight"), "800").expect("cpu.weight");

    let leaf = CgroupLeaf::open_existing(root.path(), "soma-eco").expect("open");
    for wanted in [1_u16, 4, 8, 2] {
        let share = burst::plan_with_mode(CpuBurstMode::Elastic, wanted, 8, 32, soma::CpuTier::Eco);
        assert_eq!(apply_cpu_share(&leaf, share), Ok(()));
        assert_eq!(
            std::fs::read_to_string(leaf_dir.join("cpu.weight")).expect("weight"),
            "50",
            "eco weight must stay 50 after resize to {wanted} vCPUs"
        );
    }
}

#[test]
fn prewarmed_jailed_worker_claim_updates_cgroup_for_eco_and_dedicated_even_at_booted_vcpus() {
    use crate::backend::kvm::jailed::needs_cpu_share_update;

    assert!(!needs_cpu_share_update(8, 8, soma::CpuTier::Shared));
    assert!(needs_cpu_share_update(2, 8, soma::CpuTier::Shared));
    assert!(needs_cpu_share_update(8, 8, soma::CpuTier::Dedicated));
    assert!(needs_cpu_share_update(8, 8, soma::CpuTier::Eco));
    assert!(needs_cpu_share_update(2, 8, soma::CpuTier::Eco));
}

#[test]
fn pids_max_scales_for_wide_vcpu_shapes_while_preserving_baseline() {
    use crate::backend::kvm::jailed::pids_max_for_vcpus;

    assert_eq!(pids_max_for_vcpus(1), 32);
    assert_eq!(pids_max_for_vcpus(8), 32);
    assert_eq!(pids_max_for_vcpus(12), 36);
    assert_eq!(pids_max_for_vcpus(16), 40);
}
