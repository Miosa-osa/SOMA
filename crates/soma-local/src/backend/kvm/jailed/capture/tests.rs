//! The broker's half of a jailed capture, with a test at the worker's end of the socket.

use std::io::{Read as _, Seek as _, Write as _};
use std::thread;

use soma_jail::ProbeReport;
use soma_vmm::control::Reply;

use super::super::primed::tests::{first_packet, recv_packet, test_generation, valid_report};
use super::*;

fn outputs() -> SourceOutputs {
    let file = || tempfile::tempfile().expect("file");
    SourceOutputs {
        state: file(),
        memory: file(),
        console: file(),
        overlay: Some(file()),
    }
}

/// Runs the exchange against a worker that attests `report` and answers with `answer`, and returns
/// its result with whether the worker was asked.
fn against(
    report: &ProbeReport,
    outputs: &SourceOutputs,
    answer: impl FnOnce(SourceOutputs) -> String + Send + 'static,
) -> (Result<(), String>, bool) {
    let (supervisor, far) = ControlSocket::pair().expect("pair");
    let first = first_packet(report);
    let worker = thread::spawn(move || {
        let socket = ControlSocket::adopt(far);
        socket.send(&first).expect("attest");
        // The supervisor's end is closed without a request when it does not admit this worker.
        let mut waiting = [rustix::event::PollFd::new(
            &socket,
            rustix::event::PollFlags::IN,
        )];
        rustix::event::poll(&mut waiting, None).expect("wait");
        if waiting[0].revents().contains(rustix::event::PollFlags::HUP) {
            return false;
        }
        let (request, files) = recv_packet(&socket);
        let generation = test_generation(None);
        assert_eq!(request, Request::Capture(generation.clone()));
        let files = SourceOutputs::from_descriptors(&generation, files).expect("four files");
        socket.send(&answer(files)).expect("answer");
        true
    });
    let control = Control::adopt(supervisor);
    let captured = exchange(&control, &test_generation(None), outputs, |_| ());
    drop(control);
    (captured, worker.join().expect("worker"))
}

#[test]
fn a_worker_in_a_jail_writes_the_files_it_was_sent() {
    let mut mine = outputs();
    let (captured, asked) = against(&valid_report(), &mine, |mut files| {
        files.state.write_all(b"state").expect("state");
        files.console.write_all(b"console").expect("console");
        Reply::Captured.encode()
    });
    assert_eq!((captured, asked), (Ok(()), true));
    for (file, expected) in [(&mut mine.state, "state"), (&mut mine.console, "console")] {
        let mut text = String::new();
        file.rewind().expect("rewind");
        file.read_to_string(&mut text).expect("read");
        assert_eq!(text, expected);
    }
}

#[test]
fn a_worker_outside_a_jail_is_asked_for_nothing() {
    let outside = ProbeReport {
        pid: 4_242,
        ..valid_report()
    };
    let (captured, asked) = against(&outside, &outputs(), |_| Reply::Captured.encode());
    assert!(captured.is_err_and(|why| why.contains("not inside the jail")));
    assert!(!asked);
}

#[test]
fn only_the_capture_receipt_is_a_capture_and_a_reason_is_plain_text() {
    let answered = |answer: &'static str| {
        let (captured, _) = against(&valid_report(), &outputs(), move |_| answer.to_owned());
        captured.expect_err("not captured")
    };
    assert_eq!(
        answered("rejected create: \u{1b}[2Jno KVM"),
        "create: [2Jno KVM"
    );
    assert!(answered("prepared").contains("something else"));
}

#[test]
fn a_capture_is_confined_as_a_sandbox_of_its_shape_and_gets_no_network() {
    let spec = spec(&test_generation(Some(1 << 33)), "soma-capture-test").expect("a jail");
    let share = crate::backend::kvm::resize::burst::plan(2, 2, soma::CpuTier::Shared);
    assert_eq!(spec.limits, cgroup_limits_for(1024, share, 1, None));
    assert_eq!(spec.identity, WORKER_IDENTITY);
    assert_eq!(spec.phase, Phase::Startup);
    assert_eq!(spec.rlimits.fsize_bytes, 1 << 33, "the largest file");
    let roles = spec.manifest.roles();
    assert_eq!(roles.last(), Some(&DescriptorRole::Control));
    for absent in [DescriptorRole::Tap, DescriptorRole::NetworkActivation] {
        assert!(!roles.contains(&absent));
    }
}

#[test]
fn extra_volume_fd_budget_scales_with_vcpus_and_keeps_zero_unchanged() {
    assert_eq!(extra_volume_fd_budget(0, 8), 0);
    assert_eq!(extra_volume_fd_budget(0, 0), 0);
    assert_eq!(extra_volume_fd_budget(4, 0), 20);
    assert_eq!(extra_volume_fd_budget(4, 8), 48);
    assert_eq!(extra_volume_fd_budget(4, 16), 80);
}

#[test]
fn extra_volumes_nofile_has_headroom_for_8_and_16_vcpu_shapes() {
    use soma_vmm::{
        ContractVersion, DeclaredDevices, DiskBytes, GenerationId, MachineSpec, MemoryBytes,
        VcpuCount,
    };

    let generation_for = |vcpus: u16, extra_volumes: u8| {
        let devices = DeclaredDevices::new(true, false)
            .with_volume_capacity(std::num::NonZeroU64::new(1 << 32).expect("nonzero"))
            .with_extra_volumes(extra_volumes);
        Generation::new(
            GenerationId::new([0x55; 32]).expect("generation"),
            MachineSpec::new(
                VcpuCount::new(vcpus).expect("vcpus"),
                MemoryBytes::new(1 << 30).expect("mem"),
                DiskBytes::new(4096).expect("disk"),
            )
            .with_contract(ContractVersion::new(7).expect("contract")),
            devices,
        )
    };

    let capture_8_zero = spec(&generation_for(8, 0), "soma-capture-8v-0").expect("8v zero");
    let capture_8_four = spec(&generation_for(8, 4), "soma-capture-8v-4").expect("8v four");
    let capture_16_four = spec(&generation_for(16, 4), "soma-capture-16v-4").expect("16v four");

    assert_eq!(
        capture_8_four.rlimits.nofile - capture_8_zero.rlimits.nofile,
        48
    );
    assert!(
        capture_8_four.rlimits.nofile >= 185,
        "8-vCPU extra_volumes=4 capture nofile was {}",
        capture_8_four.rlimits.nofile
    );
    assert!(
        capture_16_four.rlimits.nofile >= 280,
        "16-vCPU extra_volumes=4 capture nofile was {}",
        capture_16_four.rlimits.nofile
    );

    // Verify the launch and primed formulas match the same headroom floor for 8 and 16 vCPUs.
    let primed_slots = u32::try_from(super::super::primed_build::PRIMED_ROLES.len()).expect("len");
    let primed_8 = primed_slots
        + super::super::primed_build::CLAIM_EXTRA_FDS
        + MACHINE_FD_BUDGET
        + extra_volume_fd_budget(4, 8)
        + 8 * VCPU_FD_BUDGET;
    let primed_16 = primed_slots
        + super::super::primed_build::CLAIM_EXTRA_FDS
        + MACHINE_FD_BUDGET
        + extra_volume_fd_budget(4, 16)
        + 16 * VCPU_FD_BUDGET;
    assert!(primed_8 >= 185, "8-vCPU primed nofile was {primed_8}");
    assert!(primed_16 >= 280, "16-vCPU primed nofile was {primed_16}");
}
