use std::cell::Cell;
use std::fs;

use super::*;

/// What one whole pass over `table`, which reads at most `reads` rows, takes for strays.
fn strays(since: u64, survivors: &[i32], table: &[Process], reads: usize) -> Vec<i32> {
    let survivors = survivors.iter().copied().collect();
    let left = Cell::new(reads);
    let row = |pid| {
        left.set(left.get().checked_sub(1).expect("a row was read again"));
        let at = table.binary_search_by_key(&pid, |process| process.pid);
        at.ok().map(|at| table[at])
    };
    let mut pass = Pass::new(since, &survivors, &row, &|| false);
    let pids = table.iter().map(|process| process.pid);
    pids.filter(|pid| pass.is_stray(*pid).expect("never expires"))
        .collect()
}

#[test]
fn survivor_lists_ignore_noise_and_never_name_init() {
    assert_eq!(
        survivor_ids("412\n 77 \nnot-a-number\n\n1\n0\n-5\n"),
        [412, 77].into()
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
    let mut table = [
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

    table.sort_by_key(|process| process.pid);

    // No process is read twice, however many descend from it.
    let once = table.len();
    assert_eq!(strays(1000, &[820], &table, once), [800, 810, 811]);
    // With no list the second detached process goes too, and still nothing older does.
    assert_eq!(strays(1000, &[], &table, once), [800, 810, 811, 820, 821]);
}

#[test]
fn a_deep_line_of_descent_is_walked_once_and_a_pass_stops_when_its_time_does() {
    // Every process a session of its own under the one before it, as a `setsid` chain is.
    let depth = 5000;
    let table: Vec<Process> = (0..depth)
        .map(|index| Process {
            pid: 100 + index,
            parent: if index == 0 { 1 } else { 99 + index },
            group: 100 + index,
            session: 100 + index,
            started: 1000,
            zombie: false,
        })
        .collect();
    // Init is asked for by name and never read, so the chain costs one read a process.
    assert_eq!(strays(1000, &[], &table, table.len()).len(), table.len());

    // The clock is asked inside a walk too: the deepest process alone would read them all.
    let reads = Cell::new(0);
    let row = |pid: i32| {
        reads.set(reads.get() + 1);
        usize::try_from(pid - 100)
            .ok()
            .and_then(|at| table.get(at))
            .copied()
    };
    let survivors = BTreeSet::new();
    let expired = || reads.get() >= 10;
    let mut pass = Pass::new(1000, &survivors, &row, &expired);
    assert_eq!(pass.is_stray(99 + depth), Err(Expired));
    assert_eq!(reads.get(), 10);
}

#[test]
fn cgroup_lines_spare_the_named_subtree_and_never_the_root() {
    let text = "412\ncgroup:/docker-engine\n cgroup:/docker/ \ncgroup:/\ncgroup:relative\ncgroup:/a/../b\n";
    assert_eq!(spared_cgroups(text), ["/docker-engine", "/docker"]);
    // Plain id lines and cgroup lines do not interfere.
    assert_eq!(survivor_ids(text), [412].into());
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

#[allow(clippy::zombie_processes)]
#[test]
fn a_listed_process_that_went_before_it_was_read_costs_one_more_pass_which_finds_its_child() {
    if !crate::alone::alone(
        "survivors::tests::a_listed_process_that_went_before_it_was_read_costs_one_more_pass_which_finds_its_child",
    ) {
        return;
    }
    let since = processes::ticks_since_boot();
    let child = std::process::Command::new("/bin/sleep")
        .arg("60")
        .spawn()
        .expect("the child left behind");
    let child = i32::try_from(child.id()).expect("pid");
    // No process has the parent's number: it forked the child and exited after the listing
    // that names it and not the child. It is listed for ever after, as a kernel thread is.
    let parent = i32::MAX;
    let passes = Cell::new(0);
    let listing = |_: &dyn Fn() -> bool| {
        passes.set(passes.get() + 1);
        Some(if passes.get() == 1 {
            vec![parent]
        } else {
            vec![parent, child]
        })
    };
    let row = |pid| (pid == child).then(|| processes::row(pid)).flatten();
    let until = Instant::now() + Duration::from_secs(30);

    let reaped = sweep("/nonexistent", since, until, listing, &row);
    let settled = Instant::now() < until;
    let left = processes::row(child).is_some();
    if left {
        // SAFETY: killing the one child this test started, which nothing has collected.
        unsafe { libc::kill(child, libc::SIGKILL) };
    }

    assert!(!left, "the child outlived the sweep");
    assert_eq!(reaped, 1);
    assert!(settled, "the sweep never settled");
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
    let child = |pid| processes::row(pid).filter(|process| process.parent == own);
    let children = |expired: &dyn Fn() -> bool| -> Option<Vec<i32>> {
        let mut pids = descendants::other_pids_unless(expired)?;
        pids.retain(|pid| child(*pid).is_some());
        Some(pids)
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
    assert_eq!(
        children(&|| false).map(|pids| pids.len()),
        Some(2),
        "both children are in the table"
    );

    let reaped = sweep(
        list.to_str().expect("utf8 path"),
        since,
        Instant::now() + Duration::from_secs(5),
        children,
        &child,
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

#[allow(clippy::zombie_processes)]
#[test]
fn a_held_terminal_shell_and_its_job_are_spared_when_the_times_say_they_are_the_commands() {
    use std::io::BufRead as _;

    if !crate::alone::alone(
        "survivors::tests::a_held_terminal_shell_and_its_job_are_spared_when_the_times_say_they_are_the_commands",
    ) {
        return;
    }
    // Read before the shell starts: its start time then never reads as older than the command,
    // as when a terminal is opened in the tick the command begins in.
    let since = processes::ticks_since_boot();
    let mut shell = std::process::Command::new("/bin/sh")
        .args(["-c", "setsid sleep 60 >/dev/null & echo $!; wait"])
        .stdout(std::process::Stdio::piped())
        .spawn()
        .expect("shell");
    let mut line = String::new();
    std::io::BufReader::new(shell.stdout.take().expect("stdout"))
        .read_line(&mut line)
        .expect("the job's number");
    let job: i32 = line.trim().parse().expect("the job's number");
    let pid = i32::try_from(shell.id()).expect("pid");
    let _held = held::hold(pid);

    let row = |asked| {
        [pid, job]
            .contains(&asked)
            .then(|| processes::row(asked))
            .flatten()
    };
    let until = Instant::now() + Duration::from_secs(5);
    sweep("/nonexistent", since, until, |_| Some(vec![pid, job]), &row);

    let left = [pid, job].map(|pid| processes::row(pid).is_some_and(|process| !process.zombie));
    for (pid, left) in [job, pid].into_iter().zip([left[1], left[0]]) {
        if left {
            // SAFETY: both processes are this test's, still running, and signalled by number.
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
    }
    assert_eq!(left, [true, true], "the shell and its job");
}
