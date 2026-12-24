//! Which processes a close finds and ends.

use super::*;

#[test]
fn a_job_that_ended_under_a_reading_is_worth_one_more_and_its_child_is_then_found() {
    let row = |pid| {
        let (session, zombie) = match pid {
            30 => (30, true),
            41 => (30, false),
            50 => (50, false),
            _ => return None,
        };
        Some(Process {
            pid,
            parent: 1,
            group: pid,
            session,
            started: 1,
            zombie,
        })
    };
    let mut gone = BTreeSet::new();
    let mut read = |listed: &[i32]| members(30, listed.to_vec(), &row, &mut gone);

    // 40 forked 41 and exited after it was listed; 30 is the exited shell.
    assert_eq!(read(&[30, 40, 50]), Some(vec![]));
    assert_eq!(read(&[30, 41, 50]), Some(vec![41]));
    // What was counted once, and a stranger, ask for no further reading.
    assert_eq!(read(&[30, 40, 50]), None);
}

#[test]
fn closing_ends_a_job_whose_first_thread_has_exited() {
    // SAFETY: the child branch calls only `setsid`, `leaderless`, whose own contract covers
    // it, and `pause`, and is ended by the kill below.
    let leader = unsafe { libc::fork() };
    assert!(leader >= 0, "fork");
    if leader == 0 {
        // SAFETY: as above.
        unsafe {
            libc::setsid();
            let _job = processes::leaderless();
            loop {
                libc::pause();
            }
        }
    }
    let until = Instant::now() + Duration::from_secs(10);
    let job = loop {
        let found = processes::table()
            .into_iter()
            .find(|row| row.session == leader && row.pid != leader && row.zombie);
        if let Some(row) = found {
            break row.pid;
        }
        assert!(
            Instant::now() < until,
            "the job never lost its first thread"
        );
        thread::sleep(TEARDOWN_POLL);
    };
    let running =
        || processes::running_threads(job, &|| false).is_some_and(|threads| !threads.is_empty());
    assert!(running(), "the job runs on in its second thread");

    let session = Session {
        master: File::open("/dev/null").expect("a master nobody reads"),
        sid: leader,
        shell: pidfd::open(leader.unsigned_abs()).expect("the leader is unreaped"),
        _held: held::hold(leader),
    };
    session.end();

    while running() && Instant::now() < until {
        thread::sleep(TEARDOWN_POLL);
    }
    let survived = running();
    kill(job);
    assert!(!survived, "the job outlived the close");
}
