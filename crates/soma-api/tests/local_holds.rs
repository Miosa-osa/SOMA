//! What the production facade answers when a create asks whether an identity is taken.
//!
//! A create may take an identity nobody holds, and a tenant reads a sandbox it does not own as
//! absent. Both rest on this one answer, so a record that cannot be read must never read as "not
//! held": the create would then replace a sandbox that may be running.

#![cfg(all(target_os = "linux", target_arch = "x86_64"))]

use soma::{InstanceId, ManagedFailure, StateRecord, StateStore};
use soma_api::{LocalFacade, SandboxFacade};
use soma_local::{BackendSelection, FileStateStore, LocalRuntimeConfig};

#[test]
fn an_identity_with_no_record_is_not_held_and_one_with_an_unreadable_record_is_not_free() {
    let root = std::env::temp_dir().join(format!("soma-local-holds-{}", std::process::id()));
    let _ignored = std::fs::remove_dir_all(&root);
    let config = LocalRuntimeConfig::new(&root).with_backend(BackendSelection::Kvm);
    let mut facade = LocalFacade::open(config).expect("the facade opens without a machine");
    let absent = InstanceId::new("0a".repeat(16)).expect("identity");
    let unreadable = InstanceId::new("0b".repeat(16)).expect("identity");
    FileStateStore::open(root.clone())
        .expect("the same store")
        .create(
            &unreadable,
            StateRecord::from_bytes(b"not a machine record".to_vec()).expect("record"),
        )
        .expect("the record is written");

    assert_eq!(facade.holds(&absent), Ok(false));
    assert_eq!(facade.has_record(&absent), Ok(false));
    assert_eq!(facade.has_record(&unreadable), Ok(true));
    assert!(
        matches!(
            facade.holds(&unreadable),
            Err(ManagedFailure::StateStore(_))
        ),
        "a record that cannot be read was reported as an identity nobody holds"
    );
    let _ignored = std::fs::remove_dir_all(&root);
}

/// The start owes a deny only where a window can exist. A runtime whose machines live in this
/// process has none a restart could have left. The other answer, for machines hosted outside
/// it, needs a host with KVM and is not proved here.
#[test]
fn a_runtime_that_keeps_its_machines_in_process_holds_no_egress_window() {
    let root = std::env::temp_dir().join(format!("soma-local-windows-{}", std::process::id()));
    let _ignored = std::fs::remove_dir_all(&root);
    let config = LocalRuntimeConfig::new(&root).with_backend(BackendSelection::Kvm);

    let resident = LocalFacade::open(config).expect("the facade opens without a machine");

    assert!(!resident.holds_egress_windows());
    let _ignored = std::fs::remove_dir_all(&root);
}
