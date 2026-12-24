#![allow(unsafe_code)]

use std::cell::Cell;
use std::ffi::c_void;
use std::fs::File;
use std::os::fd::OwnedFd;
use std::os::unix::process::CommandExt as _;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use super::{Holding, PASSES, Pipes, Reading, Row, Table, held};

const GROUP: i32 = 40;

mod bound;

/// A bound no reading in these tests reaches.
fn later() -> Instant {
    Instant::now() + Duration::from_secs(60)
}

/// The clock of a reading whose time is never up.
fn never() -> bool {
    false
}

fn reading(pipes: &Pipes) -> Reading<'_> {
    Reading {
        pipes,
        expired: &never,
    }
}

/// A process table that shows one scripted set of rows per pass and repeats the last.
struct Scripted {
    passes: Vec<Vec<(i32, Row, Holding)>>,
    read: Cell<usize>,
}

impl Scripted {
    fn new(passes: Vec<Vec<(i32, Row, Holding)>>) -> Self {
        Self {
            passes,
            read: Cell::new(0),
        }
    }

    fn pass(&self) -> &[(i32, Row, Holding)] {
        let index = self.read.get().clamp(1, self.passes.len()) - 1;
        &self.passes[index]
    }

    fn find(&self, pid: i32) -> (i32, Row, Holding) {
        *self
            .pass()
            .iter()
            .find(|row| row.0 == pid)
            .expect("a listed pid")
    }
}

impl Table for Scripted {
    fn pids(&self) -> Option<Vec<i32>> {
        self.read.set(self.read.get() + 1);
        Some(self.pass().iter().map(|row| row.0).collect())
    }

    fn row(&self, pid: i32, _group: i32) -> Row {
        self.find(pid).1
    }

    fn holding(&self, pid: i32) -> Holding {
        self.find(pid).2
    }
}

#[test]
fn a_pass_in_which_a_member_went_is_not_believed_and_the_next_one_finds_its_child() {
    // 41 held the pipe, forked 42 after the table was listed, and exited before its
    // descriptors were read. Believing that pass ended the command with 42 still writing.
    let through_descriptors = Scripted::new(vec![
        vec![(41, Row::Member, Holding::Gone)],
        vec![(42, Row::Member, Holding::Held)],
    ]);
    assert!(held(GROUP, &through_descriptors, &never));
    // The same, with 41 gone before even its group could be read.
    let through_the_row = Scripted::new(vec![
        vec![(41, Row::Gone, Holding::Gone)],
        vec![(42, Row::Member, Holding::Held)],
    ]);
    assert!(held(GROUP, &through_the_row, &never));
    // 41 stayed, forked 42 after the listing, and closed its own copy before it was read.
    let without_going = Scripted::new(vec![
        vec![(41, Row::Member, Holding::Free)],
        vec![
            (41, Row::Member, Holding::Free),
            (42, Row::Member, Holding::Held),
        ],
    ]);
    assert!(held(GROUP, &without_going, &never));
}

#[test]
fn what_was_already_gone_ends_the_wait_and_a_group_that_never_settles_does_not() {
    // The exited leader is known gone before the first pass, so one pass is enough.
    let leader = Scripted::new(vec![vec![
        (GROUP, Row::Member, Holding::Gone),
        (41, Row::Member, Holding::Free),
        (7, Row::Outside, Holding::Held),
    ]]);
    assert!(!held(GROUP, &leader, &never));
    assert_eq!(
        leader.read.get(),
        2,
        "one pass and the listing that confirms it"
    );
    // A zombie nobody collects is seen gone twice and then stops counting.
    let zombie = Scripted::new(vec![vec![(41, Row::Member, Holding::Gone)]]);
    assert!(!held(GROUP, &zombie, &never));
    assert_eq!(
        zombie.read.get(),
        3,
        "two passes and the listing that confirms the second"
    );
    // A different process goes in every pass: nothing is proven, so the answer is to wait.
    let churn = Scripted::new(
        (0..=PASSES)
            .map(|pass| {
                vec![(
                    50 + i32::try_from(pass).expect("small"),
                    Row::Gone,
                    Holding::Gone,
                )]
            })
            .collect(),
    );
    assert!(held(GROUP, &churn, &never));
    assert_eq!(churn.read.get(), PASSES);
}

/// A child in its own group whose standard output is a pipe this test reads.
fn piped(program: &str, arguments: &[&str]) -> (Child, i32, File) {
    let mut child = Command::new(program)
        .args(arguments)
        .stdout(Stdio::piped())
        .process_group(0)
        .spawn()
        .expect("spawn");
    let pid = i32::try_from(child.id()).expect("pid");
    let end = File::from(OwnedFd::from(child.stdout.take().expect("stdout")));
    (child, pid, end)
}

#[test]
fn a_pipe_is_told_by_its_link_text_and_a_file_named_like_one_is_not_a_pipe() {
    let (mut holder, holder_pid, end) = piped("/bin/sleep", &["30"]);
    let pipes = Pipes::of([&end]);
    // A file whose name is exactly a pipe's link text: its link is a path and starts with `/`.
    let directory = tempfile::tempdir().expect("directory");
    let decoy = File::create(directory.path().join(&pipes.0[0])).expect("decoy");
    let mut other = Command::new("/bin/sleep")
        .arg("30")
        .stdout(decoy)
        .process_group(0)
        .spawn()
        .expect("spawn");
    let other_pid = i32::try_from(other.id()).expect("pid");

    let held_by_holder = reading(&pipes).holding(holder_pid);
    let held_by_other = reading(&pipes).holding(other_pid);
    let in_holders_group = pipes.held_in(holder_pid, later());
    let in_others_group = pipes.held_in(other_pid, later());
    for child in [&mut holder, &mut other] {
        child.kill().expect("kill");
        child.wait().expect("reap");
    }

    assert_eq!(held_by_holder, Holding::Held);
    assert_eq!(held_by_other, Holding::Free);
    assert!(in_holders_group);
    assert!(!in_others_group);
    // Reaped, so neither has a thread left to hold anything.
    assert_eq!(reading(&pipes).holding(holder_pid), Holding::Gone);
}

extern "C" fn idle(_: *mut c_void) -> *mut c_void {
    loop {
        // SAFETY: `pause` takes no arguments and only suspends the calling thread.
        unsafe { libc::pause() };
    }
}

/// Forks a process in its own group that starts a second thread and then ends only its first,
/// so its row in the process table reads as a zombie while it runs on with its descriptors.
fn leaderless() -> i32 {
    // SAFETY: the child branch below calls only `setpgid`, `pthread_create`, and the raw
    // `exit` system call before it stops, and touches none of this process's locks or
    // allocations of its own; `pthread_create` allocates through the C library, whose `fork`
    // leaves its allocator usable in the child.
    let pid = unsafe { libc::fork() };
    assert!(pid >= 0, "fork");
    if pid == 0 {
        // SAFETY: as above. `thread` is a live local the call writes one handle through, the
        // attributes are null, and `idle` matches the signature a thread start needs. The raw
        // `exit` ends this one thread; `_exit` is the fallback and ends the process.
        unsafe {
            libc::setpgid(0, 0);
            let mut thread: libc::pthread_t = std::mem::zeroed();
            if libc::pthread_create(
                &raw mut thread,
                std::ptr::null(),
                idle,
                std::ptr::null_mut(),
            ) == 0
            {
                libc::syscall(libc::SYS_exit, 0);
            }
            libc::_exit(1);
        }
    }
    pid
}

#[test]
fn a_process_whose_first_thread_has_exited_still_holds_what_its_other_threads_do() {
    // The pipe is this test's own: the forked process inherits its writing end.
    let (reader, writer) = std::io::pipe().expect("pipe");
    let end = File::from(OwnedFd::from(reader));
    let pipes = Pipes::of([&end]);
    let pid = leaderless();
    drop(writer);
    let state = || {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
        crate::processes::parse(pid, &stat).map(|row| (row.group, row.zombie))
    };
    let until = Instant::now() + Duration::from_secs(5);
    while state() != Some((pid, true)) && Instant::now() < until {
        thread::sleep(Duration::from_millis(5));
    }
    let row = state();
    let holding = reading(&pipes).holding(pid);
    let in_group = pipes.held_in(pid, later());
    // SAFETY: `kill` and `waitpid` on the child forked above, which this test alone collects;
    // a null status pointer is allowed.
    unsafe {
        libc::kill(pid, libc::SIGKILL);
        libc::waitpid(pid, std::ptr::null_mut(), 0);
    }

    assert_eq!(row, Some((pid, true)), "the row must read as a zombie");
    assert_eq!(holding, Holding::Held);
    assert!(
        in_group,
        "a zombie row with a running thread was taken for gone"
    );
}

#[test]
fn a_member_whose_name_is_not_utf8_still_holds_the_pipe_it_inherited() {
    let (reader, writer) = std::io::pipe().expect("pipe");
    let pipes = Pipes::of([&File::from(OwnedFd::from(reader))]);
    let mut child = crate::processes::cut_name(writer.into());
    let pid = i32::try_from(child.id()).expect("pid");
    let row = reading(&pipes).row(pid, pid);
    let holding = reading(&pipes).holding(pid);
    child.kill().expect("kill");
    child.wait().expect("reap");

    assert_eq!((row, holding), (Row::Member, Holding::Held));
}
