//! The ownership seam, proved against a real Host daemon on a real socket.
//!
//! The daemon here is served by the in-process development launcher, so these tests prove
//! exactly what this change claims and nothing more: the Instance identity is owned by the
//! Host and is therefore addressable and terminable from a client that did not create it. The
//! guest session is not part of that claim, because it is still resident in the process that
//! launched the machine.

use std::{
    ffi::OsStr,
    path::{Path, PathBuf},
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use soma::InstanceId;
use soma_hostd::{
    Admission, CleanRepair, CpuClass, CpuInventory, DirectoryVolumes, ExhaustedBehavior,
    GenerationId, HostProfile, Limits, MachineShape, MeasuredOverhead, MemoryClass,
    MemoryInventory, MemoryShape, NetworkInventory, OperatorLimits, OvercommitPolicy,
    OverlayIdentity, Pool, PoolAdmission, PoolKey, ProcessInventory, Runtime, SingleNode,
    StorageInventory, ValidShape, WorkloadClass,
    client::ClientError,
    daemon,
    testing::{InProcessBroker, InProcessLauncher, ProcessTable},
};
use soma_netd::ProfileDigest;
use soma_storage::{ClassName, TemplateDigest};

use super::Ownership;
use crate::backend::kvm::identity::LaunchIdentity;

#[path = "runtime/concurrency_tests.rs"]
mod concurrency;
#[path = "runtime/test_host.rs"]
pub(in crate::backend::kvm) mod host;
#[path = "runtime/refusal_tests.rs"]
mod refusal;
#[path = "runtime/refused_launch_tests.rs"]
mod refused_launch;
#[path = "runtime/restart_tests.rs"]
mod restart;

pub(super) use host::Host;

/// How long a test waits for the daemon to bind its socket.
const PATIENCE: Duration = Duration::from_secs(5);

fn instance(tag: char) -> InstanceId {
    InstanceId::new(std::iter::repeat_n(tag, 32).collect::<String>()).expect("instance")
}

/// The identity one launch attempt of `instance` takes.
fn attempt(instance: &InstanceId) -> LaunchIdentity {
    LaunchIdentity::derive(instance).expect("attempt")
}

/// The table of switch values; the opening path is pinned in `kvm.rs` (SOMA#217).
#[test]
fn only_the_off_words_of_the_ownership_switch_drop_the_socket() {
    let socket = || Some(OsStr::new("/run/soma-hostd/allocator.sock").to_owned());
    for off in ["off", "0", "false"] {
        let resolved = super::locator(socket(), Some(OsStr::new(off)));
        assert_eq!(resolved, None, "{off} leaves launches with this process");
    }
    for kept in [None, Some("on"), Some(""), Some("volumes")] {
        assert_eq!(
            super::locator(socket(), kept.map(OsStr::new)),
            socket(),
            "{kept:?} leaves a configured socket owning launches, as before the switch"
        );
    }
    assert_eq!(super::locator(None, None), None);
}

#[test]
fn no_configured_locator_keeps_the_in_process_lifecycle() {
    let ownership = Ownership::resolve(None).expect("an unconfigured Host resolves");
    assert!(
        matches!(ownership, Ownership::InProcess),
        "a Host with no Runtime owns its Instances in this process, as it always has"
    );
    let instance = instance('1');
    ownership
        .register(&instance, attempt(&instance))
        .expect("registration is nothing to do without a Host Runtime");
    assert!(
        !ownership.is_live(&instance),
        "nothing outside this process can be asked about the Instance"
    );
    assert!(
        ownership.release(&instance).expect("release"),
        "ownership no Host holds is ended by definition"
    );
}

#[test]
fn a_configured_host_runtime_that_is_not_serving_is_refused_rather_than_ignored() {
    // Inside a directory of this case's own, so the name is absent by construction rather than
    // by the hope that nothing else ever created it.
    let directory = tempfile::tempdir().expect("a temporary directory");
    let absent = directory.path().join("no-such-hostd.sock");
    let error = Ownership::resolve(Some(absent.as_os_str()))
        .err()
        .expect("a configured Runtime that nothing serves is a failure");
    assert!(
        matches!(error, ClientError::Connect(_)),
        "the refusal names the connection, so an operator is not told the request was rejected"
    );
}

/// A host that died in a launch leaves its registration, and the same request sent again is
/// cleaned up first and then launches as a second attempt.
#[test]
fn an_interrupted_launch_registers_again_once_its_first_attempt_is_cleaned_up() {
    let host = Host::serve();
    let instance = instance('6');
    let owner = host.connect();

    owner
        .register(&instance, attempt(&instance))
        .expect("first attempt registered");
    assert_eq!(
        owner.register(&instance, attempt(&instance)),
        Err(soma::BackendFailureKind::ResourceConflict),
        "a live registration cannot be replaced"
    );
    assert!(owner.release(&instance).expect("release the first attempt"));
    assert!(!owner.is_live(&instance));

    owner
        .register(&instance, attempt(&instance))
        .expect("a repeat can allocate after confirmed release");
    assert!(owner.is_live(&instance));
    assert!(
        owner
            .release(&instance)
            .expect("release the second attempt")
    );
}

#[test]
fn a_registered_instance_is_addressable_from_a_second_client() {
    let host = Host::serve();
    let instance = instance('3');

    let launcher = host.connect();
    launcher
        .register(&instance, attempt(&instance))
        .expect("the Host accepts the registration");
    // Dropping the client that registered the Instance closes its connection and nothing else,
    // which is the whole difference from the in-process handle this replaces.
    drop(launcher);

    let observer = host.connect();
    assert!(
        observer.is_live(&instance),
        "a client that never launched the Instance still addresses it by identity"
    );
    assert!(
        !observer.is_live(&self::instance('5')),
        "an identity the Host never launched is not reported live"
    );
}

#[test]
fn a_release_from_a_second_client_is_terminal() {
    let host = Host::serve();
    let instance = instance('6');

    let launcher = host.connect();
    launcher
        .register(&instance, attempt(&instance))
        .expect("the Host accepts the registration");
    drop(launcher);

    let destroyer = host.connect();
    assert!(
        destroyer.release(&instance).expect("release"),
        "a client that never launched the Instance may still end it"
    );
    assert!(
        destroyer.release(&instance).expect("repeat"),
        "the repeat is answered from the durable record rather than refused"
    );
    assert!(
        !destroyer.is_live(&instance),
        "the released Instance is no longer live"
    );
}
