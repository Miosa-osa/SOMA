use std::cell::RefCell;
use std::collections::BTreeMap;
use std::io;
use std::time::{Duration, Instant};

use soma_guest::ProgramHold;

use super::{Stopped, Tree, go, stop};
use crate::hold::Held;

const AGENT: i32 = 1;
const KERNEL_THREAD: i32 = 2;

#[derive(Default)]
struct Group {
    frozen: bool,
    members: Vec<i32>,
    /// A program inside a system call that does not end, so the group never comes to rest.
    stuck: bool,
}

/// A hierarchy in memory, whose programs may still fork while they are being stopped.
#[derive(Default)]
struct Fake {
    groups: RefCell<BTreeMap<String, Group>>,
    /// Programs that appear in the root group, each just after the one before it is moved.
    forks: RefCell<Vec<i32>>,
    no_freezer: bool,
}

impl Fake {
    fn with(groups: &[(&str, bool, &[i32])]) -> Self {
        let fake = Self::default();
        for (name, frozen, members) in groups {
            let group = Group {
                frozen: *frozen,
                members: members.to_vec(),
                stuck: false,
            };
            fake.groups.borrow_mut().insert((*name).to_owned(), group);
        }
        fake
    }

    fn members(&self, group: &str) -> Vec<i32> {
        self.groups.borrow()[group].members.clone()
    }

    fn running(&self) -> Vec<i32> {
        let groups = self.groups.borrow();
        let running = groups.values().filter(|group| !group.frozen);
        running.flat_map(|group| group.members.clone()).collect()
    }
}

impl Tree for Fake {
    fn groups(&self) -> io::Result<Vec<String>> {
        let groups = self.groups.borrow();
        Ok(groups
            .keys()
            .filter(|name| !name.is_empty() && !name.contains('/'))
            .cloned()
            .collect())
    }

    fn read(&self, group: &str, file: &str) -> io::Result<String> {
        let groups = self.groups.borrow();
        let group = groups.get(group).ok_or(io::ErrorKind::NotFound)?;
        Ok(match file {
            "cgroup.freeze" => format!("{}\n", u8::from(group.frozen)),
            "cgroup.events" => {
                let frozen = group.frozen && !group.stuck;
                format!("populated 1\nfrozen {}\n", u8::from(frozen))
            }
            "cgroup.procs" => {
                let listed: Vec<String> = group.members.iter().map(i32::to_string).collect();
                listed.join("\n")
            }
            other => panic!("{other} is not used"),
        })
    }

    fn write(&self, group: &str, file: &str, value: &str) -> io::Result<()> {
        let mut groups = self.groups.borrow_mut();
        let stands_still = |group: &Group| group.frozen && group.members.contains(&AGENT);
        assert!(!groups.values().any(stands_still), "the agent froze itself");
        match file {
            "cgroup.freeze" if self.no_freezer => return Err(io::ErrorKind::NotFound.into()),
            "cgroup.freeze" => {
                groups.get(group).ok_or(io::ErrorKind::NotFound)?;
                let below = format!("{group}/");
                for (name, frozen) in groups.iter_mut() {
                    if name == group || name.starts_with(&below) {
                        frozen.frozen = value == "1";
                    }
                }
            }
            "cgroup.procs" => {
                let pid = value.parse().expect("a pid");
                for from in groups.values_mut() {
                    from.members.retain(|member| *member != pid);
                }
                groups
                    .get_mut(group)
                    .ok_or(io::ErrorKind::NotFound)?
                    .members
                    .push(pid);
                if let Some(child) = self.forks.borrow_mut().pop() {
                    groups.get_mut("").expect("root").members.push(child);
                }
            }
            other => panic!("{other} is not used"),
        }
        Ok(())
    }

    fn make(&self, group: &str) -> io::Result<()> {
        self.groups
            .borrow_mut()
            .entry(group.to_owned())
            .or_default();
        Ok(())
    }

    fn remove(&self, group: &str) -> io::Result<()> {
        let mut groups = self.groups.borrow_mut();
        if groups
            .get(group)
            .is_some_and(|group| !group.members.is_empty())
        {
            return Err(io::ErrorKind::ResourceBusy.into());
        }
        groups.remove(group);
        Ok(())
    }

    fn is_program(&self, pid: i32) -> bool {
        pid > KERNEL_THREAD
    }

    fn agent_group(&self) -> io::Result<String> {
        let groups = self.groups.borrow();
        let mut groups = groups.iter();
        let found = groups.find(|(_, group)| group.members.contains(&AGENT));
        Ok(found.expect("the agent is somewhere").0.clone())
    }
}

fn soon() -> Instant {
    Instant::now() + Duration::from_secs(20)
}

#[test]
fn every_program_stands_still_and_only_what_was_stopped_runs_on() {
    let fake = Fake::with(&[
        ("", false, &[AGENT, KERNEL_THREAD, 40, 41]),
        ("containers", false, &[50]),
        // Stopped by its owner before.
        ("paused", true, &[60]),
    ]);
    // Two that are born while their parents are being moved.
    *fake.forks.borrow_mut() = vec![43, 42];

    let (stopped, programs) = stop(&fake, soon()).expect("a freezer");
    assert_eq!(programs, ProgramHold::Held);
    assert_eq!(fake.running(), [AGENT, KERNEL_THREAD]);

    go(&fake, stopped);
    let mut root = fake.members("");
    root.sort_unstable();
    assert_eq!(root, [AGENT, KERNEL_THREAD, 40, 41, 42, 43]);
    assert!(!fake.groups.borrow()["containers"].frozen);
    assert!(fake.groups.borrow()["paused"].frozen);
    assert!(!fake.groups.borrow().contains_key("soma-held"));
}

#[test]
fn a_program_that_never_comes_to_rest_costs_the_budget_and_is_let_go_like_the_others() {
    let fake = Fake::with(&[("", false, &[AGENT, 40]), ("containers", false, &[50])]);
    fake.groups
        .borrow_mut()
        .get_mut("containers")
        .expect("group")
        .stuck = true;
    let begun = Instant::now();

    let (stopped, programs) = stop(&fake, begun + Duration::from_millis(30)).expect("a freezer");
    assert_eq!(programs, ProgramHold::Incomplete);
    assert!(begun.elapsed() < Duration::from_secs(10));
    assert_eq!(fake.running(), [AGENT]);

    go(&fake, stopped);
    assert_eq!(fake.running(), [AGENT, 40, 50]);
}

#[test]
fn a_kernel_without_a_freezer_stops_nothing() {
    let mut fake = Fake::with(&[("", false, &[AGENT, 40])]);
    fake.no_freezer = true;
    stop(&fake, soon()).expect_err("no freezer");
    assert_eq!(fake.running(), [AGENT, 40]);
    assert_eq!(fake.groups.borrow().len(), 1);
}

#[test]
fn a_group_that_went_away_while_it_was_stopped_is_no_trouble() {
    let fake = Fake::with(&[("", false, &[AGENT])]);
    go(
        &fake,
        Stopped {
            groups: vec!["soma-held".to_owned(), "gone".to_owned()],
            agent: Some("gone/below".to_owned()),
        },
    );
    assert_eq!(fake.running(), [AGENT]);
}

#[test]
fn an_agent_that_was_moved_into_a_group_is_not_stopped_with_it_and_goes_back() {
    for home in ["init", "init/below"] {
        let fake = Fake::with(&[
            ("", false, &[KERNEL_THREAD]),
            ("init", false, &[40]),
            ("init/below", false, &[41]),
            ("other", false, &[50]),
        ]);
        let agent = AGENT.to_string();
        fake.write(home, "cgroup.procs", &agent).expect("moved");

        let (stopped, programs) = stop(&fake, soon()).expect("a freezer");
        assert_eq!(programs, ProgramHold::Held);
        assert_eq!(fake.running(), [KERNEL_THREAD, AGENT], "in {home}");

        go(&fake, stopped);
        assert!(fake.members(home).contains(&AGENT));
        let mut running = fake.running();
        running.sort_unstable();
        assert_eq!(running, [AGENT, KERNEL_THREAD, 40, 41, 50]);
    }
}

#[test]
fn a_hold_that_ended_by_itself_is_still_told_to_its_host_once() {
    let fake = Fake::with(&[("", false, &[AGENT, 40])]);
    let (stopped, _) = stop(&fake, soon()).expect("a freezer");
    let since = Instant::now()
        .checked_sub(Duration::from_secs(31))
        .expect("an instant");
    let mut held = Held {
        now: Some((stopped, since)),
        untold: 0,
    };

    let millis = held.end_overdue(&fake);
    assert!(millis >= 31_000);
    assert_eq!(fake.running(), [AGENT, 40]);
    assert_eq!(held.end(&fake), millis);
    assert_eq!(held.end(&fake), 0);
}
