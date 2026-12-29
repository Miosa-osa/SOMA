use super::*;

#[test]
fn compilations_that_meet_on_a_new_store_all_get_a_stage() {
    for _ in 0..100 {
        let store = tempfile::tempdir().expect("store");
        let start = std::sync::Barrier::new(8);
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    start.wait();
                    CompileStage::create(store.path()).expect("stage");
                });
            }
        });
    }
}
