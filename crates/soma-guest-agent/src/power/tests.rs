use super::*;

#[test]
fn the_commands_are_installed_once_and_an_image_s_own_is_kept() {
    let directory = std::env::temp_dir().join(format!("soma-power-{}", std::process::id()));
    let _ignored = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory).expect("directory");
    std::fs::write(directory.join("reboot"), b"image's own").expect("image command");
    assert_eq!(install_into(&directory), 4);
    assert_eq!(
        std::fs::read(directory.join("reboot")).expect("kept"),
        b"image's own"
    );
    assert!(
        std::fs::read_to_string(directory.join("miosa-power"))
            .expect("installed")
            .contains("kill \"-$signal\" 1")
    );
    assert_eq!(
        install_into(&directory),
        0,
        "a second boot installs nothing"
    );
    let _ignored = std::fs::remove_dir_all(&directory);
}

/// Every guest has kernel threads, so every shutdown waited out the whole grace for them.
#[test]
fn only_a_process_that_can_still_exit_is_waited_for() {
    let mut child = std::process::Command::new("/bin/sleep")
        .arg("30")
        .spawn()
        .expect("child");
    let pid = i32::try_from(child.id()).expect("pid");
    assert!(any_running([pid]));

    child.kill().expect("kill");
    let deadline = Instant::now() + Duration::from_secs(10);
    while processes::row(pid).is_some_and(|row| !row.zombie) {
        assert!(Instant::now() < deadline, "the child never exited");
        thread::sleep(Duration::from_millis(1));
    }
    // Where the test may see it, process 2 is the parent of the kernel's own threads.
    let kernel = std::fs::read_to_string("/proc/2/comm")
        .is_ok_and(|name| name.trim_end() == "kthreadd")
        .then_some(2);
    assert!(!any_running([pid].into_iter().chain(kernel)));
    child.wait().expect("collected");

    let leaderless = processes::leaderless();
    assert!(any_running([leaderless]));
    // SAFETY: both calls name this test's own child, which nothing else collects, and
    // `waitpid` is given no status to write.
    unsafe {
        libc::kill(leaderless, libc::SIGKILL);
        libc::waitpid(leaderless, std::ptr::null_mut(), 0);
    }
}

#[test]
fn each_init_shutdown_signal_names_its_request() {
    assert_eq!(Request::from_signal(libc::SIGUSR2), Some(Request::PowerOff));
    assert_eq!(Request::from_signal(libc::SIGTERM), Some(Request::Restart));
    assert_eq!(Request::from_signal(libc::SIGUSR1), Some(Request::Halt));
    assert_eq!(
        Request::from_signal(libc::SIGINT),
        Some(Request::CtrlAltDel)
    );
    assert_eq!(Request::from_signal(libc::SIGHUP), None);
}

#[test]
fn only_a_restart_prints_a_line_the_host_reads_as_one() {
    let lines = [
        Request::Restart,
        Request::CtrlAltDel,
        Request::PowerOff,
        Request::Halt,
    ]
    .map(|request| console::bounded_line(&request.announcement()));
    let read = |line: &String| soma_guest::RESTART_REQUEST_LINES.contains(&line.trim_end());
    assert!(lines[..2].iter().all(read));
    assert!(!lines[2..].iter().any(read));
}

/// The test process is not init, so the request is read and never acted on.
#[test]
fn a_shutdown_signal_arrives_as_its_request() {
    let read_end = install().expect("handlers installed");
    // SAFETY: `raise` sends the signal to this process, whose handler only writes a byte.
    unsafe { libc::raise(libc::SIGUSR2) };
    assert_eq!(next(read_end), Some(Request::PowerOff));
}
