//! Virtio block queue tuning applied before the capture point.
//!
//! Virtio block devices are virtual SSD-backed queues rather than rotational disks, so marking
//! them non-rotational, selecting the `none` scheduler, and completing I/O on the submitting CPU
//! (`rq_affinity=2`) removes scheduler overhead and cross-CPU cache bouncing on every I/O.
//! Every write is best-effort so a kernel without one of these sysfs knobs still boots cleanly.

use std::{fs, path::Path};

const SYS_BLOCK: &str = "/sys/block";

/// Tunes every `vd*` block device exposed under `/sys/block`.
pub(super) fn tune_virtio_queues() {
    tune_virtio_queues_in(Path::new(SYS_BLOCK));
}

pub(super) fn tune_virtio_queues_in(sys_block: &Path) {
    let Ok(entries) = fs::read_dir(sys_block) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if !name.starts_with("vd") {
            continue;
        }
        let queue = entry.path().join("queue");
        let _ = fs::write(queue.join("rotational"), "0");
        let _ = fs::write(queue.join("scheduler"), "none");
        let _ = fs::write(queue.join("rq_affinity"), "2");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tunes_only_virtio_block_queues_and_ignores_other_devices() {
        let root = tempfile::tempdir().expect("tempdir");
        for dev in ["vda", "vdb", "loop0"] {
            let queue = root.path().join(dev).join("queue");
            fs::create_dir_all(&queue).expect("queue dir");
            fs::write(queue.join("rotational"), "1").expect("seed rotational");
            fs::write(queue.join("scheduler"), "mq-deadline").expect("seed scheduler");
            fs::write(queue.join("rq_affinity"), "1").expect("seed rq_affinity");
        }
        tune_virtio_queues_in(root.path());
        for dev in ["vda", "vdb"] {
            let queue = root.path().join(dev).join("queue");
            assert_eq!(fs::read_to_string(queue.join("rotational")).unwrap(), "0");
            assert_eq!(fs::read_to_string(queue.join("scheduler")).unwrap(), "none");
            assert_eq!(fs::read_to_string(queue.join("rq_affinity")).unwrap(), "2");
        }
        let loop_queue = root.path().join("loop0/queue");
        assert_eq!(
            fs::read_to_string(loop_queue.join("rotational")).unwrap(),
            "1"
        );
        assert_eq!(
            fs::read_to_string(loop_queue.join("scheduler")).unwrap(),
            "mq-deadline"
        );
    }
}
