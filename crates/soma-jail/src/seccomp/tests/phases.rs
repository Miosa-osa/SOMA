//! Request sign extension and the exact difference between the startup and steady phases.

use super::*;
use crate::seccomp::{ioctls::IOCTL_RULES, policy::RULES};

#[test]
fn ioctl_musl_sign_extension_preserves_the_exact_request_and_phase() {
    let signed = |request: u32| u64::from(request) | (u64::from(u32::MAX) << 32);
    let args = |request| [0, request, 0, 0, 0, 0];
    let cpuid = 0xc008_ae05;
    let set_irqchip = 0x8208_ae63;
    assert_eq!(
        run(Phase::Startup, nr("ioctl"), args(signed(cpuid))),
        bpf::RET_ALLOW
    );
    assert_eq!(
        run(Phase::SteadyState, nr("ioctl"), args(signed(cpuid))),
        bpf::RET_ALLOW
    );
    assert_eq!(
        run(Phase::Startup, nr("ioctl"), args(signed(set_irqchip))),
        bpf::RET_ALLOW
    );
    assert_eq!(
        run(Phase::SteadyState, nr("ioctl"), args(signed(set_irqchip))),
        bpf::RET_KILL_PROCESS
    );
    assert_eq!(
        run(Phase::Startup, nr("ioctl"), args(signed(0xc008_ae06))),
        bpf::RET_KILL_PROCESS
    );
    assert_eq!(
        run(Phase::Startup, nr("ioctl"), args(signed(0x0000_ae03))),
        bpf::RET_KILL_PROCESS
    );
    assert_eq!(
        run(
            Phase::Startup,
            nr("ioctl"),
            args(u64::from(cpuid) | (1 << 32))
        ),
        bpf::RET_KILL_PROCESS
    );
}

#[test]
fn phase_difference_is_exactly_the_documented_set() {
    let mut computed = startup_only_syscalls();
    computed.sort_unstable();
    let mut documented = policy::STARTUP_ONLY.to_vec();
    documented.sort_unstable();
    assert_eq!(computed, documented);
    let mut steady: Vec<&str> = ioctls::IOCTL_RULES
        .iter()
        .filter(|rule| rule.phases == ioctls::IoctlPhases::Both)
        .map(|rule| rule.name)
        .collect();
    steady.sort_unstable();
    let mut documented = ioctls::STEADY_REQUESTS.to_vec();
    documented.sort_unstable();
    assert_eq!(steady, documented);
    let tightened: Vec<&str> = policy::RULES
        .iter()
        .filter(|rule| rule.steady.is_some_and(|steady| steady != rule.startup))
        .map(|rule| rule.name)
        .collect();
    assert_eq!(tightened, ["mmap", "mprotect", "prctl"]);
    assert!(
        policy::RULES
            .iter()
            .any(|rule| rule.startup == ArgCheck::IoctlAllowlist)
    );
}

/// A capture boots its source machine from a kernel and reads it under the startup filter alone.
#[test]
fn a_cold_boot_and_its_capture_fit_the_startup_filter() {
    for name in [
        "KVM_GET_API_VERSION",
        "KVM_GET_VCPU_MMAP_SIZE",
        "KVM_CREATE_VM",
        "KVM_SET_TSS_ADDR",
        "KVM_CREATE_IRQCHIP",
        "KVM_CREATE_PIT2",
        "KVM_CREATE_VCPU",
        "KVM_SET_CPUID2",
        "KVM_SET_SREGS",
        "KVM_SET_REGS",
        "KVM_SET_SIGNAL_MASK",
        "KVM_IOEVENTFD",
        "KVM_IRQFD",
        "KVM_RUN",
        "KVM_GET_IRQCHIP",
        "KVM_GET_PIT2",
        "KVM_GET_CLOCK",
        "KVM_GET_XSAVE",
        "KVM_GET_LAPIC",
        "KVM_GET_MSRS",
    ] {
        let rule = IOCTL_RULES.iter().find(|rule| rule.name == name);
        let request = u64::from(rule.expect(name).request);
        let verdict = run(Phase::Startup, nr("ioctl"), [3, request, 0, 0, 0, 0]);
        assert_eq!(verdict, bpf::RET_ALLOW, "{name}");
    }
    for name in [
        "read", "write", "lseek", "pread64", "fsync", "fstat", "clone",
    ] {
        assert!(RULES.iter().any(|rule| rule.name == name), "{name}");
    }
    // This is why the files of a capture have their length before the worker gets them.
    let ftruncate = 77;
    assert_ne!(
        run(Phase::Startup, ftruncate, [3, 0, 0, 0, 0, 0]),
        bpf::RET_ALLOW
    );
}

#[test]
fn primed_claim_syscalls_narrow_after_steady_state_seal() {
    let zero = [0; 6];
    // Before sealing, a parked sterile worker can receive claim FDs, inspect them with fstat,
    // bring up vCPU/device event loops, and invoke seccomp to narrow its own filter.
    for name in [
        "recvmsg",
        "sendto",
        "fstat",
        "eventfd2",
        "epoll_create1",
        "timerfd_create",
        "rt_sigaction",
        "seccomp",
    ] {
        assert_eq!(
            run(Phase::Startup, nr(name), zero),
            bpf::RET_ALLOW,
            "startup must allow {name} for primed prepare/claim/seal"
        );
    }
    // After sealing to SteadyState, every startup-only syscall becomes a kill while control I/O
    // remains allowed.
    for name in [
        "open",
        "openat",
        "execveat",
        "eventfd2",
        "epoll_create1",
        "timerfd_create",
        "rt_sigaction",
        "seccomp",
    ] {
        assert_eq!(
            run(Phase::SteadyState, nr(name), zero),
            bpf::RET_KILL_PROCESS,
            "steady state must kill {name} after claim seal"
        );
    }
    for name in ["recvmsg", "sendto", "fstat"] {
        assert_eq!(
            run(Phase::SteadyState, nr(name), zero),
            bpf::RET_ALLOW,
            "steady state keeps {name} for control and disk I/O"
        );
    }
}
