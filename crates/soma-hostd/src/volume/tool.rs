//! Running one filesystem tool while other volumes are locked, checked and handed out.

use std::{
    ffi::OsString,
    fs::{File, OpenOptions},
    io::{Read as _, Seek as _, SeekFrom},
    path::Path,
    process::{Child, Command, ExitStatus, Stdio},
    sync::{Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

/// Held while a tool is started, and while the store takes or gives back a volume's lock.
///
/// A child holds a copy of every descriptor of this process until it runs its own program, and a
/// file lock lasts as long as any copy does. Two volumes are checked at the same time, so without
/// this the start of one tool could keep the lock of the other volume after its check ended.
static STARTING: Mutex<()> = Mutex::new(());

/// Waits out a tool that is being started, and keeps others from starting while it is held.
pub(crate) fn no_tool_starting() -> MutexGuard<'static, ()> {
    STARTING.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Runs one tool to its end.
pub(super) fn run(command: Command) -> std::io::Result<ExitStatus> {
    start(command)?.wait()
}

fn start(mut command: Command) -> std::io::Result<Child> {
    let _starting = no_tool_starting();
    let child = command.spawn()?;
    // What the command still holds for the child goes before another tool can copy it.
    drop(command);
    Ok(child)
}

/// Whether the ext4 filesystem in `volume` asks for multiple mount protection.
///
/// `e2fsck` then sleeps before it checks anything, for a time the filesystem names, which a guest
/// can set to days on its own volume. No host tool sets this feature. Only the first superblock
/// counts: under `-p` the tool reports a bad one and does not go on to a copy.
/// The tool replays the guest's journal before it looks, and that can set the feature as well.
fn waits_before_it_checks(mut volume: &File) -> bool {
    const SUPERBLOCK: u64 = 1024;
    const MMP: u8 = 0x01;
    let mut fields = [0_u8; 0x64];
    volume.seek(SeekFrom::Start(SUPERBLOCK)).is_ok()
        && volume.read_exact(&mut fields).is_ok()
        && fields[0x38..0x3a] == [0x53, 0xef]
        && fields[0x61] & MMP != 0
}

/// Waits for a check of `volume` to end, and ends it when the volume makes it sleep.
///
/// A sleeping tool has replayed the journal and not begun to repair, so nothing is cut short.
/// The pauses follow the time already spent, so they add little to a check of any length.
fn finish(mut tool: Child, volume: &File) -> std::io::Result<ExitStatus> {
    let started = Instant::now();
    loop {
        if let Some(status) = tool.try_wait()? {
            return Ok(status);
        }
        if waits_before_it_checks(volume) {
            tool.kill()?;
            return tool.wait();
        }
        let pause = started.elapsed() / 50;
        std::thread::sleep(pause.clamp(Duration::from_millis(1), Duration::from_millis(250)));
    }
}

/// Checks `file` with `fsck` under the volume's lock, or answers `None` when that did not run.
pub(super) fn check(fsck: &Path, argv: Vec<OsString>, file: &Path) -> Option<i32> {
    let volume = OpenOptions::new().read(true).write(true).open(file).ok()?;
    volume.try_lock().ok()?;
    if waits_before_it_checks(&volume) {
        return None;
    }
    // The tool holds the lock as its standard input, which it does not read, so the volume stays
    // locked until the tool is gone, also when this process is not there to wait for it.
    let mut command = Command::new(fsck);
    command
        .args(argv)
        .stdin(Stdio::from(volume.try_clone().ok()?));
    let status = start(command).and_then(|tool| finish(tool, &volume));
    let _none_starting = no_tool_starting();
    drop(volume);
    status.ok()?.code()
}

#[cfg(all(test, unix))]
mod tests {
    use super::super::{Ext4, RepairOutcome, VolumeRepair};
    use crate::VolumeId;

    /// The volume is also the script the stand-in for `e2fsck` runs, which leaves a process behind
    /// as a daemon killed during a check leaves the tool.
    #[test]
    fn a_volume_stays_locked_while_its_tool_outlives_this_process() {
        let checked = VolumeId::new([9; 16]).expect("nonzero");
        let directory = tempfile::tempdir().expect("temp dir");
        let file = directory.path().join("volume.img");
        let tools = Ext4::at("/bin/sh", "/bin/sh");
        let try_lock = || std::fs::File::open(&file).expect("open").try_lock();

        std::fs::write(&file, "exec 3<&0\nsleep 5 >/dev/null 2>&1 &\n").expect("write");
        assert_eq!(tools.repair(checked, &file).outcome, RepairOutcome::Clean);
        assert!(matches!(try_lock(), Err(std::fs::TryLockError::WouldBlock)));

        let free = directory.path().join("free.img");
        std::fs::write(&free, "exit 0\n").expect("write");
        assert_eq!(tools.repair(checked, &free).outcome, RepairOutcome::Clean);
        let free = std::fs::File::open(&free).expect("open");
        free.try_lock().expect("a check that ended holds nothing");
    }

    /// The feature is the 0x0100 bit of the incompatible features, so of their second byte.
    #[test]
    fn a_volume_that_would_make_the_tool_sleep_is_refused_without_running_it() {
        let checked = VolumeId::new([9; 16]).expect("nonzero");
        let directory = tempfile::tempdir().expect("temp dir");
        let file = directory.path().join("volume.img");
        let ok = if std::path::Path::new("/bin/true").exists() {
            "/bin/true"
        } else {
            "/usr/bin/true"
        };
        let tools = Ext4::at(ok, ok);
        let mut image = vec![0_u8; 4096];
        image[1024 + 0x38..1024 + 0x3a].copy_from_slice(&[0x53, 0xef]);
        // What `mkfs.ext4` sets: filetype, extents, 64bit, flex_bg and the checksum seed.
        image[1024 + 0x60..1024 + 0x64].copy_from_slice(&0x22c2_u32.to_le_bytes());
        std::fs::write(&file, &image).expect("write");
        assert_eq!(tools.repair(checked, &file).outcome, RepairOutcome::Clean);

        image[1024 + 0x61] |= 0x01;
        std::fs::write(&file, &image).expect("write");
        assert_eq!(tools.repair(checked, &file).outcome, RepairOutcome::Failed);
        let file = std::fs::File::open(&file).expect("open");
        file.try_lock().expect("a refused check holds nothing");
    }
    /// The volume is again the script, and sets the feature as a journal replay would.
    #[test]
    fn a_check_that_its_volume_sends_to_sleep_is_ended() {
        let checked = VolumeId::new([9; 16]).expect("nonzero");
        let directory = tempfile::tempdir().expect("temp dir");
        let file = directory.path().join("volume.img");
        let script = "printf '\\001' | dd of=\"$0\" bs=1 seek=1121 conv=notrunc 2>/dev/null\nexec sleep 60\n";
        let mut image = script.as_bytes().to_vec();
        image.resize(4096, b'\n');
        image[1024 + 0x38..1024 + 0x3a].copy_from_slice(&[0x53, 0xef]);
        image[1024 + 0x60..1024 + 0x64].copy_from_slice(&0x22c2_u32.to_le_bytes());
        std::fs::write(&file, &image).expect("write");

        let started = std::time::Instant::now();
        let receipt = Ext4::at("/bin/sh", "/bin/sh").repair(checked, &file);
        assert_eq!(receipt.outcome, RepairOutcome::Failed);
        assert!(started.elapsed() < std::time::Duration::from_secs(30));
        let file = std::fs::File::open(&file).expect("open");
        file.try_lock()
            .expect("a check that was ended holds nothing");
    }
}
