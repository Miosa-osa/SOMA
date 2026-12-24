use super::*;
use crate::contained_read;

#[test]
fn resolver_and_hosts_files_are_rendered_from_launch_material() {
    assert_eq!(
        resolver_file([10, 0, 0, 1]),
        "nameserver 10.0.0.1\noptions timeout:2 attempts:2\n"
    );
    assert_eq!(
        hosts_file("soma-abc", [10, 0, 0, 2]),
        "127.0.0.1 localhost\n10.0.0.2 soma-abc\n"
    );
}

#[test]
fn repair_refuses_an_unverified_target_before_it_opens_a_control_socket() {
    assert_eq!(target::require(target::COMPILED), Ok(()));
    assert_eq!(
        target::require(target::TargetAbi {
            architecture: "aarch64",
            ..target::VERIFIED
        }),
        Err(NetworkError {
            step: NetworkStep::UnsupportedTarget,
            errno: libc::ENOTSUP,
        })
    );
}

#[test]
fn reading_flags_of_a_missing_interface_fails_with_a_kernel_errno() {
    let socket = control_socket().expect("datagram socket");
    let error = get_flags(&socket, "soma-none0", NetworkStep::LinkDown).expect_err("missing");
    assert_eq!(error.step, NetworkStep::LinkDown);
    assert_eq!(error.errno, libc::ENODEV);
}

#[test]
fn a_fifo_where_a_names_file_goes_is_replaced_and_never_waited_for() {
    let etc = tempfile::tempdir().expect("directory");
    let paths = ["resolv.conf", "hosts"].map(|name| etc.path().join(name));
    for path in &paths {
        contained_read::fifo(path);
    }
    // With its other end open the first one no longer refuses a writer.
    let _reader = std::fs::File::options()
        .read(true)
        .write(true)
        .open(&paths[0])
        .expect("both ends");

    assert_eq!(names::write(etc.path(), "resolver\n", "hosts\n"), Ok(()));

    let read = |path| std::fs::read_to_string(path).expect("a file");
    assert_eq!(paths.each_ref().map(read), ["resolver\n", "hosts\n"]);
}

#[test]
fn a_names_file_is_written_where_it_is_when_no_file_can_be_made_beside_it() {
    let etc = tempfile::tempdir().expect("directory");
    let paths = ["resolv.conf", "hosts"].map(|name| etc.path().join(name));
    // A full disk refuses the file beside each one; so does a directory at its name.
    for name in [".resolv.conf.soma", ".hosts.soma"] {
        std::fs::create_dir(etc.path().join(name)).expect("directory");
    }
    // What a container that mounted the file holds is the file itself and not its name.
    let held = paths.each_ref().map(|path| {
        std::fs::write(path, "what an earlier network left, and longer").expect("file");
        std::fs::File::open(path).expect("held")
    });

    assert_eq!(names::write(etc.path(), "resolver\n", "hosts\n"), Ok(()));

    let read = |file| std::io::read_to_string(file).expect("text");
    assert_eq!(held.map(read), ["resolver\n", "hosts\n"]);
}

#[test]
fn a_fork_names_itself_in_the_hosts_file_when_nothing_of_its_link_changed() {
    let etc = tempfile::tempdir().expect("directory");
    let hosts = etc.path().join("hosts");
    std::fs::write(&hosts, "10.0.0.2 soma-source\n").expect("file");
    let network = LaunchNetwork::new(
        3,
        1,
        [2, 0, 0, 0, 0, 1],
        [10, 0, 0, 2],
        30,
        [10, 0, 0, 1],
        [10, 0, 0, 1],
        1,
    )
    .expect("network");
    let reconnect = |name, forked| reconnect(etc.path(), &network, &network, name, forked);
    let read = || std::fs::read_to_string(&hosts).expect("a file");

    // The same sandbox on a new session keeps what the workload wrote there.
    assert_eq!(reconnect("soma-source", false), Ok(()));
    assert_eq!(read(), "10.0.0.2 soma-source\n");

    assert_eq!(reconnect("soma-fork", true), Ok(()));
    assert_eq!(read(), "127.0.0.1 localhost\n10.0.0.2 soma-fork\n");
}
