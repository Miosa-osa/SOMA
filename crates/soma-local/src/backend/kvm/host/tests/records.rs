//! What the record of a host's jails says after a restart, for a host that wrote none, and for a
//! launch that failed.
//!
//! No jail can be built without root, so what is left of one here is its root directory, which
//! the recovery removes exactly as it does a real one; a file inside it stands for whatever kept
//! a teardown from removing it. The cgroup leaf is one that is already gone.

use std::{ffi::OsStr, fs, path::Path};

use soma::BackendFailureKind;

use super::{ONE, channel, instance};
use crate::backend::kvm::{
    KvmBackend, Role,
    host::jail_record::{self, Asked},
    jailed::{self, Anchors},
    lifecycle::Force,
};

fn anchors(cgroup_root: &Path, jail_roots: &Path) -> Option<Anchors> {
    let worker = std::env::current_exe().expect("any file stands for the worker");
    Anchors::configured_from(
        Some(cgroup_root.as_os_str()),
        Some(jail_roots.as_os_str()),
        Some(worker.as_os_str()),
        None,
    )
    .ok()
}

/// A record that is empty, as a power loss could leave one that was named before its bytes were
/// on disk, proves nothing while the boot that wrote it runs. After a restart nothing of that
/// boot runs, and the record must not fail every release and every launch of its Instance for
/// good.
#[test]
fn a_record_left_unreadable_by_an_earlier_boot_does_not_hold_its_instance() {
    let sockets = tempfile::tempdir().expect("socket directory");
    let socket = sockets.path().join(format!("{ONE}.sock"));
    let record = socket.with_extension("jail");
    let other = sockets.path().join("fedcba9876543210fedcba9876543210.jail");
    let staged = sockets
        .path()
        .join("00000000000000000000000000000000.jail-new");
    assert!(jail_record::settled_in(
        &socket,
        None,
        Asked::ToRelease,
        Some("aaaa")
    ));

    fs::write(&record, b"").expect("a record cut short");
    fs::write(&other, b"soma-0123\n").expect("a whole record of another Instance");
    fs::write(&staged, b"soma-45").expect("a record staged and never named");
    assert!(
        !jail_record::settled_in(&socket, None, Asked::ToRelease, Some("aaaa")),
        "in the boot that wrote it, a record that cannot be read proves nothing"
    );
    assert!(record.exists() && staged.exists());

    assert!(
        jail_record::settled_in(&socket, None, Asked::ToRelease, Some("bbbb")),
        "no process of an earlier boot is left for it to name"
    );
    assert!(!record.exists() && !staged.exists());
    assert!(other.exists(), "a whole record still names a jail root");
    // Swept once: what is unreadable from here on was written in this boot.
    fs::write(&record, b"").expect("a record cut short in this boot");
    assert!(!jail_record::settled_in(
        &socket,
        None,
        Asked::ToRelease,
        Some("bbbb")
    ));
    // A boot the kernel does not name sweeps nothing.
    assert!(!jail_record::settled_in(
        &socket,
        None,
        Asked::ToRelease,
        None
    ));
}

/// A host built before the record wrote none, so no record is not proof of no jail: the leaf
/// such a host's launch would have built for the Instance is looked for all the same.
#[test]
fn an_instance_with_no_record_is_not_settled_while_its_jail_is_left() {
    let cgroup_root = tempfile::tempdir().expect("cgroup root");
    let jail_roots = tempfile::tempdir().expect("jail roots");
    let sockets = tempfile::tempdir().expect("socket directory");
    let socket = sockets.path().join(format!("{ONE}.sock"));
    let jail_root = jail_roots.path().join(jailed::leaf_of(ONE));
    fs::create_dir(&jail_root).expect("the jail root an old host left");
    let residue = jail_root.join("residue");
    fs::write(&residue, b"").expect("what keeps the jail root from being removed");
    let anchors = anchors(cgroup_root.path(), jail_roots.path());

    assert!(
        !jail_record::settled(&socket, anchors.as_ref(), Asked::ToRelease),
        "nothing written down is not a jail proven gone"
    );
    fs::remove_file(&residue).expect("the jail root empties");
    assert!(jail_record::settled(
        &socket,
        anchors.as_ref(),
        Asked::ToRelease
    ));
    assert!(!jail_root.exists(), "and the jail root went with it");
    // A host that builds no jails has none to look for.
    assert!(jail_record::settled(&socket, None, Asked::ToRelease));
}

/// A launch that failed has no machine and so no release to come. The jail its teardown could
/// not prove gone is written beside the socket, and the next launch and the next release of the
/// Instance are held to it until it is reclaimed.
#[test]
fn the_jail_a_failed_launch_left_is_written_down_and_reclaimed() {
    let cgroup_root = tempfile::tempdir().expect("cgroup root");
    let jail_roots = tempfile::tempdir().expect("jail roots");
    let sockets = tempfile::tempdir().expect("socket directory");
    let socket = sockets.path().join(format!("{ONE}.sock"));
    let anchors = anchors(cgroup_root.path(), jail_roots.path());
    let left = "soma-prewarm-0123456789abcdef0123456789abcdef";
    let jail_root = jail_roots.path().join(left);
    fs::create_dir(&jail_root).expect("jail root");
    let residue = jail_root.join("residue");
    fs::write(&residue, b"").expect("what keeps the jail root from being removed");

    jail_record::note_leaves(&socket, &[left.to_owned()]);

    assert_eq!(
        fs::read_to_string(socket.with_extension("jail")).expect("the record"),
        format!("{left}\n")
    );
    assert!(!socket.with_extension("jail-new").exists());
    assert!(!jail_record::settled(
        &socket,
        anchors.as_ref(),
        Asked::ToRelease
    ));
    fs::remove_file(&residue).expect("the jail root empties");
    assert!(jail_record::settled(
        &socket,
        anchors.as_ref(),
        Asked::ToRelease
    ));
    assert!(!jail_root.exists() && !socket.with_extension("jail").exists());
}

/// Only a teardown that was not proven is remembered, and it is handed over once.
#[test]
fn only_an_unproven_teardown_is_remembered_for_the_record() {
    // Its own, so that no test that writes a record takes what this one left.
    let left = jailed::Left::new();
    left.leave("soma-prewarm-proven".to_owned(), true);
    left.leave("soma-prewarm-unproven".to_owned(), false);
    left.leave("soma-prewarm-unproven".to_owned(), false);
    assert_eq!(left.take(), ["soma-prewarm-unproven"]);
    assert!(left.take().is_empty());
}

/// A host that launched after a teardown it could not prove names that jail in its record beside
/// its machine's. Proving the machine's jail gone is not proving the other, so the release is
/// refused and the record goes on naming the one that is left, for this host asked again and for
/// whoever is asked once it is gone.
#[test]
fn a_release_keeps_the_record_of_a_jail_it_could_not_reclaim() {
    let cgroup_root = tempfile::tempdir().expect("cgroup root");
    let jail_roots = tempfile::tempdir().expect("jail roots");
    let sockets = tempfile::tempdir().expect("socket directory");
    let socket = sockets.path().join(format!("{ONE}.sock"));
    let record = socket.with_extension("jail");
    let left = "soma-prewarm-0123456789abcdef0123456789abcdef";
    let residue = jail_roots.path().join(left).join("residue");
    fs::create_dir(jail_roots.path().join(left)).expect("jail root");
    fs::write(&residue, b"").expect("what keeps the jail root from being removed");
    // The host: it holds its name, and its machine's jail is one a release proves gone.
    let _listener = channel::bind(&socket).expect("the host's name");
    let mut host = KvmBackend::owned_as(Role::MachineHost, None, Some(OsStr::new("off")))
        .expect("a backend that registers nothing");
    host.jail = anchors(cgroup_root.path(), jail_roots.path());
    jail_record::note_leaves(&socket, &[jailed::leaf_of(ONE), left.to_owned()]);

    for _again in 0..2 {
        assert_eq!(
            jail_record::release(&mut host, &instance(ONE), Force::Immediately, &socket).err(),
            Some(BackendFailureKind::CleanupFailure)
        );
        assert_eq!(
            fs::read_to_string(&record).expect("the record"),
            format!("{left}\n"),
            "the machine's jail is forgotten and the other is not"
        );
    }
    assert!(!jail_record::settled(
        &socket,
        host.jail.as_ref(),
        Asked::ToLaunch
    ));

    fs::remove_file(&residue).expect("the jail root empties");
    jail_record::release(&mut host, &instance(ONE), Force::Immediately, &socket)
        .expect("every jail the record named is proven gone");
    assert!(!record.exists() && !jail_roots.path().join(left).exists());
}

/// A record names few jails. One more than it holds is refused, and the jails it already names
/// stay named: none is dropped to make room for a newer one.
#[test]
fn a_full_record_is_not_rewritten_without_the_jails_it_names() {
    let sockets = tempfile::tempdir().expect("socket directory");
    let socket = sockets.path().join(format!("{ONE}.sock"));
    let record = socket.with_extension("jail");
    let leaf = |number: usize| format!("soma-prewarm-{number}");

    jail_record::note_leaves(&socket, &[leaf(0), leaf(1)]);
    // One already named is not named twice.
    jail_record::note_leaves(&socket, &[leaf(1), leaf(2), leaf(3)]);
    let full = format!("{}\n{}\n{}\n{}\n", leaf(0), leaf(1), leaf(2), leaf(3));
    assert_eq!(fs::read_to_string(&record).expect("the record"), full);

    jail_record::note_leaves(&socket, &[leaf(4)]);
    assert_eq!(fs::read_to_string(&record).expect("the record"), full);
    assert!(!socket.with_extension("jail-new").exists());
}

/// A record that could not be opened may be whole, and what it names would be lost with it. The
/// sweep of a new boot removes nothing while one is there, and is not marked as done.
#[test]
fn a_record_that_could_not_be_looked_at_is_not_swept() {
    let sockets = tempfile::tempdir().expect("socket directory");
    let socket = sockets.path().join(format!("{ONE}.sock"));
    let unseen = sockets.path().join("fedcba9876543210fedcba9876543210.jail");
    let cut_short = sockets.path().join("00000000000000000000000000000000.jail");
    // A name that resolves to itself fails to open with an error that is not "no such file".
    std::os::unix::fs::symlink(&unseen, &unseen).expect("a record that cannot be opened");
    fs::write(&cut_short, b"soma-01").expect("a record cut short");

    assert!(jail_record::settled_in(
        &socket,
        None,
        Asked::ToRelease,
        Some("cccc")
    ));
    assert!(fs::symlink_metadata(&unseen).is_ok() && cut_short.exists());
    assert!(!sockets.path().join("jail-records-of-boot-cccc").exists());

    // Once it can be read it is a whole record, and the sweep that was owed runs.
    fs::remove_file(&unseen).expect("the name is freed");
    fs::write(&unseen, b"soma-0123\n").expect("a whole record");
    assert!(jail_record::settled_in(
        &socket,
        None,
        Asked::ToRelease,
        Some("cccc")
    ));
    assert!(unseen.exists() && !cut_short.exists());
    assert!(sockets.path().join("jail-records-of-boot-cccc").exists());
}

/// A host built before the record holds no lock on its leaf either, so a leaf of the Instance's
/// name that no record names may hold the machine of a host that is still running. A launch does
/// not kill what is in it: it is refused. A release, which was asked to end the Instance, does.
#[test]
fn a_launch_does_not_kill_what_a_leaf_no_record_names_holds() {
    let cgroup_root = tempfile::tempdir().expect("cgroup root");
    let jail_roots = tempfile::tempdir().expect("jail roots");
    let sockets = tempfile::tempdir().expect("socket directory");
    let socket = sockets.path().join(format!("{ONE}.sock"));
    let anchors = anchors(cgroup_root.path(), jail_roots.path());
    let leaf = cgroup_root.path().join(jailed::leaf_of(ONE));
    let jail_root = jail_roots.path().join(jailed::leaf_of(ONE));
    fs::create_dir(&leaf).expect("the leaf an older host built");
    fs::create_dir(&jail_root).expect("and its jail root");
    // Outside cgroupfs the kill file is a plain one that keeps what is written to it.
    let kill = leaf.join("cgroup.kill");
    fs::write(&kill, "").expect("the leaf's kill file");
    let killed = || !fs::read(&kill).expect("the leaf's kill file").is_empty();

    for events in [Some("populated 1\n"), None] {
        match events {
            Some(events) => fs::write(leaf.join("cgroup.events"), events).expect("events"),
            // A leaf whose state cannot be read is not known to be empty.
            None => fs::remove_file(leaf.join("cgroup.events")).expect("no events"),
        }
        assert!(!jail_record::settled(
            &socket,
            anchors.as_ref(),
            Asked::ToLaunch
        ));
        assert!(!killed() && jail_root.exists());
    }

    let _unproven = jail_record::settled(&socket, anchors.as_ref(), Asked::ToRelease);
    assert!(killed(), "a release ends what the leaf holds");
}
