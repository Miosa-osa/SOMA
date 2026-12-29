//! What a resume leaves for the same resume sent again (ADR 0118).

use super::super::super::super::repeated::earlier;
use super::*;

/// The Suspension is spent with the answer lost, whether the process lived to destroy it or a
/// recovery did.
#[test]
fn a_spent_suspension_still_names_the_sandbox_its_resume_started() {
    for interrupted in [false, true] {
        let root = tempfile::tempdir().expect("root");
        let suspensions = Suspensions::at(root.path());
        let mut engine = happy(&MemoryStateStore::new());
        let suspension = suspended(&mut engine, &suspensions, 'a', 'b');
        let first = resuming(&suspension, 'c');
        let id = &suspension.suspension_id;
        if interrupted {
            let mut claim = suspensions.claim_for(&first).expect("claim");
            claim.write(&Mark::of(&first)).expect("marked");
            let begun = earlier(&mut engine, &suspensions, id, &operation('c')).expect("read");
            let begun = begun.expect("a resume under way is named");
            assert_eq!(begun.instance_id, instance('c'));
            assert!(begun.receipt.is_none(), "nothing runs yet");
            let opened = suspensions.open(&claim, &first).expect("opened");
            engine.launch_machine(opened.launch(&first)).expect("ran");
            drop(claim);
            settle_interrupted(&mut engine, &suspensions);
        } else {
            resume(&mut engine, &suspensions, &first).expect("resumed");
        }
        assert!(suspensions.header(id).is_err(), "it is spent");

        let mut ask = |by| earlier(&mut engine, &suspensions, id, &operation(by)).expect("read");
        let again = ask('c').expect("remembered");
        assert_eq!(again.instance_id, instance('c'));
        assert_eq!(again.tenant, "tenant");
        assert!(again.receipt.is_some(), "its sandbox runs");
        assert!(ask('e').is_none(), "another operation started nothing");

        // Once the sandbox has ended there is none to return.
        let destroy = DestroyMachineRequest::new(operation('d'), instance('c'));
        engine.destroy_machine(destroy).expect("destroyed");
        let ended = earlier(&mut engine, &suspensions, id, &operation('c')).expect("read");
        assert!(ended.is_none_or(|ended| ended.receipt.is_none()));
    }
}
