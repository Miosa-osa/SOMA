use super::*;

#[test]
fn survivor_lists_ignore_noise_and_never_name_init() {
    assert_eq!(
        survivor_ids("412\n 77 \nnot-a-number\n\n1\n0\n-5\n"),
        [412, 77]
    );
    assert!(survivor_ids("").is_empty());
}

#[test]
fn a_command_that_ran_over_takes_only_what_it_started_and_nothing_listed() {
    // The command began at tick 1000. Rows are (pid, parent, group, session, started).
    let row = |pid, parent, group, session, started| Process {
        pid,
        parent,
        group,
        session,
        started,
        zombie: false,
    };
    let table = [
        row(300, 1, 300, 300, 400),    // the terminal's shell, opened long before
        row(910, 300, 910, 300, 1200), // a job typed at it while the command ran
        row(350, 1, 350, 350, 500),    // a dev server an earlier command left on purpose
        row(920, 350, 350, 350, 1300), // its worker, forked while the command ran
        row(925, 1, 350, 350, 1300),   // another, orphaned since, still in the server's session
        row(930, 350, 930, 930, 1300), // and one the server put in a session of its own
        row(800, 1, 800, 1, 1000),     // the command's own group leader
        row(810, 1, 810, 810, 1050),   // what it detached with `setsid`
        row(811, 810, 811, 810, 1060), // and that process's child
        row(820, 1, 820, 820, 1070),   // a second detached process, which the list names
        row(821, 820, 821, 820, 1080),
    ];

    assert_eq!(strays(1000, &[820], &table), [800, 810, 811]);
    // With no list the second detached process goes too, and still nothing older does.
    assert_eq!(strays(1000, &[], &table), [800, 810, 811, 820, 821]);
}

#[test]
fn cgroup_lines_spare_the_named_subtree_and_never_the_root() {
    let text = "412\ncgroup:/docker-engine\n cgroup:/docker/ \ncgroup:/\ncgroup:relative\ncgroup:/a/../b\n";
    assert_eq!(spared_cgroups(text), ["/docker-engine", "/docker"]);
    // Plain id lines and cgroup lines do not interfere.
    assert_eq!(survivor_ids(text), [412]);
    let spared = spared_cgroups(text);
    assert!(cgroup_spared(&spared, "0::/docker-engine\n"));
    assert!(cgroup_spared(&spared, "0::/docker/3f9c\n"));
    assert!(cgroup_spared(&spared, "0::/docker/3f9c/sub\n"));
    // A sibling that merely shares a prefix is not under the named cgroup.
    assert!(!cgroup_spared(&spared, "0::/docker-other\n"));
    assert!(!cgroup_spared(&spared, "0::/\n"));
    assert!(!cgroup_spared(&spared, ""));
    assert!(!cgroup_spared(&[], "0::/docker\n"));
}

#[test]
fn the_command_sweep_is_inert_outside_pid_one() {
    assert_eq!(sweep_command_strays(SURVIVORS_FILE, 0, Instant::now()), 0);
}

// The sweep under test is what reaps the stray, as init does for any orphan.
#[allow(clippy::zombie_processes)]
#[test]
fn the_command_sweep_keeps_the_listed_survivor_and_kills_and_collects_the_stray() {
    // The sweep signals what its table shows and collects any child, so it runs in a process
    // whose only children are this test's, over a table of exactly those children. Init's
    // table is the whole guest, which no test run may be handed.
    if !crate::alone::alone(
        "survivors::tests::the_command_sweep_keeps_the_listed_survivor_and_kills_and_collects_the_stray",
    ) {
        return;
    }
    let own = i32::try_from(std::process::id()).expect("pid");
    let children = || -> Vec<Process> {
        processes::table()
            .into_iter()
            .filter(|process| process.parent == own)
            .collect()
    };
    let since = processes::ticks_since_boot();
    // `setsid` execs `sleep` in place when it is not a group leader, so the child's id is
    // the session id.
    let survivor = std::process::Command::new("/usr/bin/setsid")
        .args(["/bin/sleep", "60"])
        .spawn()
        .expect("survivor");
    let stray = std::process::Command::new("/bin/sleep")
        .arg("60")
        .spawn()
        .expect("stray");
    let directory = tempfile::tempdir().expect("a directory for the list");
    let list = directory.path().join("survivors");
    fs::write(&list, format!("{}\n", survivor.id())).expect("list");
    assert_eq!(children().len(), 2, "both children are in the table");

    let reaped = sweep(
        list.to_str().expect("utf8 path"),
        since,
        Instant::now() + Duration::from_secs(5),
        children,
    );

    let row = |pid: u32| fs::read_to_string(format!("/proc/{pid}/stat")).ok();
    assert_eq!(reaped, 1, "exactly the stray was collected");
    assert!(row(stray.id()).is_none(), "the stray outlived the sweep");
    assert!(
        row(survivor.id()).is_some_and(|stat| !stat.contains(") Z ")),
        "the listed survivor was killed"
    );
    // SAFETY: killing the one child this test started and still has.
    unsafe { libc::kill(i32::try_from(survivor.id()).expect("pid"), libc::SIGKILL) };
}
