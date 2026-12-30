//! Stopping the device thread, which needs no VM.

use std::{fs::File, time::Instant};

use super::*;
use crate::{
    DeviceSet, MachineContract,
    x86_64::{
        DeviceIdentity, SandboxDisks, devices::build_bus, layout::GuestLayout, memory::GuestRam,
    },
};

/// Waits until the thread has taken what `kick` told it, which only a thread that runs does.
fn served(kick: &EventFd) {
    let watched = Epoll::new().unwrap();
    let event = EpollEvent::new(EventSet::IN, 0);
    watched
        .ctl(ControlOperation::Add, kick.as_raw_fd(), event)
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    while watched.wait(0, &mut [EpollEvent::default()]).unwrap() > 0 {
        assert!(Instant::now() < deadline, "the thread serves nothing");
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// A disk flush of the host held the pause for as long as it took, and past every wait around it
/// the sandbox was lost to it.
#[test]
fn a_device_thread_that_cannot_stop_in_time_runs_on() {
    let devices = DeviceSet::new(false, false);
    let root: File = tempfile::tempfile().unwrap();
    root.set_len(4096).unwrap();
    let disks = SandboxDisks {
        root,
        overlay: None,
        volume: None,
        volume_placeholder: false,
    };
    let identity = DeviceIdentity {
        guest_cid: 3,
        guest_mac: [2, 0, 0, 0, 0, 1],
    };
    let contract = MachineContract::V1;
    let bus = build_bus(disks, identity, devices, contract, None, false).unwrap();
    let shared = Arc::new(SharedBus::new(bus));
    let layout = GuestLayout::new(contract.min_memory_bytes()).unwrap();
    let ram = GuestRam::map(layout).unwrap();
    let host_work = EventFd::new(libc::EFD_NONBLOCK).unwrap();
    let kick = host_work.try_clone().unwrap();
    let routes = DeviceRoutes {
        notify: NotifyFds::none(),
        irq: IrqLines::create(devices).unwrap(),
    };
    // The thread needs the bus before it looks at anything it is asked, so it is as stuck on it
    // as it is in a flush, wherever it is when it is asked to stop.
    let stuck = shared.lock();
    let spawned = EventLoop::spawn(Arc::clone(&shared), ram.shared(), routes, host_work, None);
    let Ok(mut event_loop) = spawned else {
        panic!("the thread starts");
    };

    let asked = Instant::now();
    let Err(running) = event_loop.park_within(Duration::from_millis(50)) else {
        panic!("a stuck thread cannot be parked");
    };
    assert!(asked.elapsed() < Duration::from_secs(5));
    event_loop = running;
    drop(stuck);

    // It serves what comes next, and the request that was taken back does not stop it later.
    for _ in 0..2 {
        kick.write(1).unwrap();
        served(&kick);
    }

    // Parked and resumed, it can be asked again.
    let Ok(Some(parked)) = event_loop.park_within(Duration::from_secs(20)) else {
        panic!("an idle thread parks");
    };
    let Ok(resumed) = parked.resume() else {
        panic!("the thread starts again");
    };
    let (report, ..) = resumed.stop().expect("the thread reports");
    assert!(report.host_wakeups >= 2, "{report:?}");
}

#[test]
fn host_wakeup_signals_config_change_irq_for_extra_volume_slots() {
    let devices = DeviceSet::FULL.with_extra_volumes(4);
    let root: File = tempfile::tempfile().unwrap();
    root.set_len(4096).unwrap();
    let overlay: File = tempfile::tempfile().unwrap();
    overlay.set_len(4096).unwrap();
    let volume: File = tempfile::tempfile().unwrap();
    volume.set_len(4096).unwrap();
    let disks = SandboxDisks {
        root,
        overlay: Some(overlay),
        volume: Some(volume),
        volume_placeholder: true,
    };
    let identity = DeviceIdentity {
        guest_cid: 3,
        guest_mac: [2, 0, 0, 0, 0, 1],
    };
    let contract = MachineContract::V3;
    let bus = build_bus(disks, identity, devices, contract, None, false).unwrap();
    let shared = Arc::new(SharedBus::new(bus));
    let layout = GuestLayout::new(contract.min_memory_bytes()).unwrap();
    let ram = GuestRam::map(layout).unwrap();
    let host_work = EventFd::new(libc::EFD_NONBLOCK).unwrap();
    let kick = host_work.try_clone().unwrap();
    let routes = DeviceRoutes {
        notify: NotifyFds::none(),
        irq: IrqLines::create(devices).unwrap(),
    };

    let Ok(event_loop) =
        EventLoop::spawn(Arc::clone(&shared), ram.shared(), routes, host_work, None)
    else {
        panic!("the thread starts");
    };

    {
        let mut guard = shared.lock();
        guard
            .extra_volume_mut(0)
            .expect("slot 0")
            .signal_config_change();
        guard
            .extra_volume_mut(3)
            .expect("slot 3")
            .signal_config_change();
    }
    kick.write(1).unwrap();
    served(&kick);

    let (report, ..) = event_loop.stop().expect("the thread reports");
    assert!(
        report.slots[usize::from(Slot::ExtraVolume0.index())].interrupts >= 1,
        "{report:?}"
    );
    assert_eq!(
        report.slots[usize::from(Slot::ExtraVolume1.index())].interrupts,
        0
    );
    assert!(
        report.slots[usize::from(Slot::ExtraVolume3.index())].interrupts >= 1,
        "{report:?}"
    );
}
