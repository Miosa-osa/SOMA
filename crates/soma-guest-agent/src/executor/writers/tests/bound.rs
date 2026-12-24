//! The time bound of a reading, with the clock in the test's hands.
//!
//! Each case lets the reading's time run out at its first step, then its second, and so on
//! until the reading completes. Every step that ends a reading early is one place the bound is
//! asked about, so a check that goes missing changes the count.

use std::cell::{Cell, RefCell};
use std::fs::File;
use std::io::Read as _;
use std::os::fd::OwnedFd;
use std::os::unix::process::CommandExt as _;
use std::process::{Command, Stdio};
use std::time::Instant;

use super::super::{Holding, Pipes, Reading, Row, Table, held};
use super::later;

/// A clock whose time is up from the `step`th time it is asked on.
fn up_at(step: usize) -> impl Fn() -> bool {
    let asked = Cell::new(0);
    move || {
        asked.set(asked.get() + 1);
        asked.get() >= step
    }
}

/// The exited leader 40 and two running members that hold nothing, with every read recorded.
struct Recorded(RefCell<Vec<String>>);

impl Table for Recorded {
    fn pids(&self) -> Option<Vec<i32>> {
        self.0.borrow_mut().push("pids".to_owned());
        Some(vec![42, 40, 41])
    }

    fn row(&self, pid: i32, _group: i32) -> Row {
        self.0.borrow_mut().push(format!("row {pid}"));
        Row::Member
    }

    fn holding(&self, pid: i32) -> Holding {
        self.0.borrow_mut().push(format!("holding {pid}"));
        if pid == 40 {
            Holding::Gone
        } else {
            Holding::Free
        }
    }
}

#[test]
fn a_pass_whose_time_runs_out_reads_no_further_member_and_answers_as_held() {
    let mut reads = Vec::new();
    let complete = loop {
        let table = Recorded(RefCell::new(Vec::new()));
        let answer = held(40, &table, &up_at(reads.len() + 1));
        let read = table.0.into_inner();
        if !answer {
            break read;
        }
        reads.push(read.len());
    };
    // Before the pass, before each of three rows, before each of three members, and before
    // each of the three pids of the listing that confirms the pass: ten places, and at each
    // the table has been read exactly as far as the step before it.
    assert_eq!(reads, [0, 1, 2, 3, 4, 5, 6, 8, 8, 8]);
    assert_eq!(
        complete,
        [
            "pids",
            "row 42",
            "row 40",
            "row 41",
            "holding 42",
            "holding 40",
            "holding 41",
            "pids"
        ]
    );
}

#[test]
fn the_shipped_reading_of_a_member_answers_as_held_wherever_its_time_runs_out() {
    let (read_end, _write_end) = std::io::pipe().expect("pipe");
    let end = File::from(OwnedFd::from(read_end));
    let pipes = Pipes::of([&end]);
    // One thread and three descriptors, none of them the pipe. The shell says when it runs,
    // and then waits for a line that never comes: `spawn` can return while the kernel is still
    // closing the descriptors this process marked close-on-exec, and a count taken then is of
    // a table the reading below no longer finds.
    let mut member = Command::new("/bin/sh")
        .args(["-c", "echo ready; read line"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .expect("spawn");
    let mut ready = [0_u8; 6];
    member
        .stdout
        .as_mut()
        .expect("its output")
        .read_exact(&mut ready)
        .expect("the shell runs");
    let pid = i32::try_from(member.id()).expect("pid");
    let count = |directory: &str| {
        std::fs::read_dir(format!("/proc/{pid}/{directory}"))
            .expect("listing")
            .count()
    };
    let (threads, descriptors) = (count("task"), count("fd"));

    let mut cut_short = 0;
    let answer = loop {
        let expired = up_at(cut_short + 1);
        let reading = Reading {
            pipes: &pipes,
            expired: &expired,
        };
        match reading.holding(pid) {
            Holding::Held => cut_short += 1,
            answer => break answer,
        }
    };
    let no_table = Reading {
        pipes: &pipes,
        expired: &|| true,
    }
    .pids();
    let group_in_time = pipes.held_in(pid, later());
    let group_at_the_bound = pipes.held_in(pid, Instant::now());
    member.kill().expect("kill");
    member.wait().expect("reap");

    assert_eq!(answer, Holding::Free, "in time, it holds none of the pipes");
    // Each thread before and after the descriptors, the listing itself, and each descriptor.
    assert_eq!(cut_short, 2 * threads + 1 + descriptors);
    assert_eq!(no_table, None, "the table was listed past the bound");
    // The same through the entry the output loop calls, on the real clock.
    assert!(!group_in_time);
    assert!(group_at_the_bound);
}
