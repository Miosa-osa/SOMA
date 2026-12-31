//! Proofs that [`JailSpec::validate`] refuses every unsafe field, and that [`LeafName`]
//! refuses every name that could escape the cgroup root.
//!
//! Each case starts from one complete specification and changes exactly one field, so a
//! rejection can only be attributed to the field under test.

use super::*;
use crate::manifest::DescriptorRole;

fn spec() -> JailSpec {
    JailSpec {
        identity: Identity {
            uid: 60_001,
            gid: 60_001,
        },
        leaf: LeafName::new("vmm-0001").expect("valid leaf"),
        limits: CgroupLimits {
            memory_max_bytes: 256 << 20,
            cpu_max: CpuMax {
                quota_us: 100_000,
                period_us: 100_000,
            },
            cpu_max_burst_us: Some(100_000),
            cpu_weight: Some(100),
            cpuset_cpus: None,
            pids_max: 8,
            io_max: None,
        },
        rlimits: Rlimits {
            nofile: 64,
            nproc: 8,
            fsize_bytes: 1 << 30,
            address_space_bytes: None,
        },
        manifest: DescriptorManifest::new(vec![DescriptorRole::Control]).expect("manifest"),
        phase: Phase::Startup,
    }
}

#[test]
fn accepts_a_complete_specification() {
    assert_eq!(spec().validate(), Ok(()));
}

#[test]
fn rejects_root_and_overflow_identities() {
    for uid in [0, 65_534, 65_535] {
        let mut bad = spec();
        bad.identity.uid = uid;
        assert_eq!(bad.validate(), Err(SpecError::Identity));
    }
}

#[test]
fn rejects_unsafe_leaf_names() {
    for name in ["", ".", "..", "../x", "a/b", ".hidden", "with space"] {
        assert_eq!(LeafName::new(name), Err(SpecError::LeafName), "{name:?}");
    }
    assert!(LeafName::new("vmm-1.a_b").is_ok());
}

#[test]
fn rejects_invalid_limits() {
    let mut bad = spec();
    bad.limits.memory_max_bytes = 0;
    assert_eq!(bad.validate(), Err(SpecError::MemoryMaxZero));
    let mut bad = spec();
    bad.limits.cpu_max.quota_us = 999;
    assert_eq!(bad.validate(), Err(SpecError::CpuMaxInvalid));
    let mut bad = spec();
    bad.limits.cpu_max.period_us = 1_000_001;
    assert_eq!(bad.validate(), Err(SpecError::CpuMaxInvalid));
    for invalid_weight in [0, 10_001] {
        let mut bad = spec();
        bad.limits.cpu_weight = Some(invalid_weight);
        assert_eq!(bad.validate(), Err(SpecError::CpuWeightInvalid));
    }
    let mut bad = spec();
    bad.limits.cpuset_cpus = Some("7-0".to_owned());
    assert_eq!(bad.validate(), Err(SpecError::CpusetInvalid));
    let mut bad = spec();
    bad.limits.cpuset_cpus = Some(String::new());
    assert_eq!(bad.validate(), Err(SpecError::CpusetInvalid));
    let mut good = spec();
    good.limits.cpuset_cpus = Some("0-7,16-23".to_owned());
    assert_eq!(good.validate(), Ok(()));
    let mut bad = spec();
    bad.limits.pids_max = 0;
    assert_eq!(bad.validate(), Err(SpecError::PidsMaxZero));
    let mut bad = spec();
    bad.limits.io_max = Some(IoMax {
        major: 8,
        minor: 0,
        read_bytes_per_second: 0,
        write_bytes_per_second: 0,
        read_iops: 0,
        write_iops: 0,
    });
    assert_eq!(bad.validate(), Err(SpecError::IoMaxInvalid));
}

#[test]
fn accepts_a_quota_for_multiple_cpus() {
    let mut machine = spec();
    machine.limits.cpu_max.quota_us = 16 * machine.limits.cpu_max.period_us;
    machine.limits.cpu_weight = Some(800);
    assert_eq!(machine.validate(), Ok(()));
    machine.limits.cpu_weight = Some(1);
    assert_eq!(machine.validate(), Ok(()));
    machine.limits.cpu_weight = Some(10_000);
    assert_eq!(machine.validate(), Ok(()));
    machine.limits.cpu_weight = None;
    assert_eq!(machine.validate(), Ok(()));
}

#[test]
fn nofile_must_cover_every_sealed_slot() {
    let mut bad = spec();
    bad.rlimits.nofile = 4;
    assert_eq!(
        bad.validate(),
        Err(SpecError::NofileTooSmall { required: 5 })
    );
    bad.rlimits.nofile = 5;
    assert_eq!(bad.validate(), Ok(()));
}

#[test]
fn only_the_startup_phase_launches() {
    let mut bad = spec();
    bad.phase = Phase::SteadyState;
    assert_eq!(bad.validate(), Err(SpecError::UnlaunchablePhase));
}
