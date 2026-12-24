use super::*;

#[test]
fn listing_a_missing_directory_is_empty_and_unpin_is_idempotent() {
    let dir = tempfile::tempdir().expect("tempdir");
    let missing = dir.path().join("none");
    assert!(NetNamespace::list(&missing).expect("list").is_empty());
    assert_eq!(
        NetNamespace::unpin(&missing.join("x")).expect("absent"),
        Unpinned::AlreadyAbsent
    );
}

#[test]
fn creating_without_privilege_fails_typed_and_leaves_no_pin() {
    if NetNamespace::probe_privilege().is_ok() {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let error = NetNamespace::create(dir.path(), "probe").expect_err("unprivileged");
    assert_eq!(
        error,
        Error::MissingPrivilege("CAP_NET_ADMIN and CAP_SYS_ADMIN")
    );
    assert!(NetNamespace::list(dir.path()).expect("list").is_empty());
}

#[test]
fn a_namespace_whose_thread_ended_early_leaves_no_pin() {
    let dir = tempfile::tempdir().expect("tempdir");
    let error = NetNamespace::create_with(dir.path(), "early", |_| panic!("ended early"))
        .expect_err("no namespace");
    let step = Step::Thread;
    assert_eq!(error, Error::Kernel { step, errno: 0 });
    assert!(NetNamespace::list(dir.path()).expect("list").is_empty());
}
