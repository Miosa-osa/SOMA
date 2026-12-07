use super::*;
use crate::virtio::{GuestAddress, GuestMemory as _};
use crate::x86_64::layout::{KERNEL_START, MIN_RAM_BYTES};

#[test]
fn maps_writes_and_rejects_out_of_range_writes() {
    let mut ram = GuestRam::map(GuestLayout::new(MIN_RAM_BYTES).unwrap()).unwrap();
    ram.write(KERNEL_START, b"SOMA").unwrap();
    ram.write(MIN_RAM_BYTES - 4, b"SOMA").unwrap();
    assert!(ram.write(MIN_RAM_BYTES - 3, b"SOMA").is_err());
    assert!(ram.write(u64::MAX, b"S").is_err());
    assert_eq!(ram.layout().ram_bytes(), MIN_RAM_BYTES);
}

#[test]
fn shared_view_round_trips_and_checks_every_range() {
    let mut ram = GuestRam::map(GuestLayout::new(MIN_RAM_BYTES).unwrap()).unwrap();
    ram.write(KERNEL_START, &[1, 2, 3, 4]).unwrap();
    let shared = ram.shared();
    drop(ram);
    let mut buf = [0_u8; 4];
    shared
        .read_bytes(GuestAddress(KERNEL_START), &mut buf)
        .unwrap();
    assert_eq!(buf, [1, 2, 3, 4]);
    shared
        .write_obj_at(GuestAddress(KERNEL_START + 8), 0xdead_beef_u32)
        .unwrap();
    assert_eq!(
        shared
            .read_obj_at::<u32>(GuestAddress(KERNEL_START + 8))
            .unwrap(),
        0xdead_beef
    );
    assert!(shared.check_range(GuestAddress(0), MIN_RAM_BYTES).is_ok());
    assert!(shared.check_range(GuestAddress(1), MIN_RAM_BYTES).is_err());
    assert!(shared.check_range(GuestAddress(u64::MAX), 1).is_err());
    assert!(
        shared
            .read_bytes(GuestAddress(MIN_RAM_BYTES - 2), &mut buf)
            .is_err()
    );
    assert!(
        shared
            .write_bytes(GuestAddress(MIN_RAM_BYTES), &[0])
            .is_err()
    );
}

#[test]
fn aligned_u16_reads_and_writes_never_tear_under_concurrency() {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    let ram = GuestRam::map(GuestLayout::new(MIN_RAM_BYTES).unwrap()).unwrap();
    let shared = Arc::new(ram.shared());
    let addr = GuestAddress(KERNEL_START + 2);
    shared.write_obj_at(addr, 0x00ff_u16).unwrap();

    let stop = Arc::new(AtomicBool::new(false));
    let writer_ram = Arc::clone(&shared);
    let writer_stop = Arc::clone(&stop);
    let writer = std::thread::spawn(move || {
        let mut toggle = false;
        while !writer_stop.load(Ordering::Relaxed) {
            let value = if toggle { 0x0100_u16 } else { 0x00ff_u16 };
            writer_ram.write_obj_at(addr, value).unwrap();
            toggle = !toggle;
        }
    });

    for _ in 0..200_000 {
        let observed = shared.read_obj_at::<u16>(addr).unwrap();
        assert!(
            observed == 0x00ff || observed == 0x0100,
            "observed torn u16 value: {observed:#06x}"
        );
    }
    stop.store(true, Ordering::Relaxed);
    writer.join().unwrap();
}

#[test]
fn shared_view_splits_access_across_contiguous_boot_and_hotplug_boundary() {
    use crate::memory_layout::{HOTPLUG_MIN_BLOCK_BYTES, HotplugRegion};
    let boot_bytes = 4 * 1024 * 1024 * 1024_u64;
    let layout = GuestLayout::new(boot_bytes).unwrap();
    let region = HotplugRegion::new(layout, HOTPLUG_MIN_BLOCK_BYTES).unwrap();
    assert_eq!(region.guest_start, layout.guest_end());

    let mut ram = GuestRam::map(layout).unwrap();
    ram.attach_hotplug(region).unwrap();
    let shared = ram.shared();

    let start = GuestAddress(layout.guest_end() - 4096);
    assert!(shared.check_range(start, 8192).is_ok());

    let pattern: Vec<u8> = (0_usize..8192)
        .map(|i| u8::try_from(i % 251).unwrap())
        .collect();
    shared.write_bytes(start, &pattern).unwrap();
    let mut read_back = vec![0_u8; 8192];
    shared.read_bytes(start, &mut read_back).unwrap();
    assert_eq!(read_back, pattern);
}
