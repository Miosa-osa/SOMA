use super::*;

/// A record pruned while a translation of its bundle survives could never be released
/// again: the replay would find no record and a table it does not own.
#[test]
fn a_released_record_is_kept_while_any_object_of_its_bundle_remains() {
    let names = BundleNames::new("0a0b0c0d");
    let only = |name: &str| BTreeSet::from([name.to_owned()]);
    let none = BTreeSet::new();
    assert!(!still_named("0a0b0c0d", &none, &none, &none));
    assert!(still_named("0a0b0c0d", &only("0a0b0c0d"), &none, &none));
    assert!(still_named(
        "0a0b0c0d",
        &none,
        &only(&names.host_veth),
        &none
    ));
    assert!(still_named(
        "0a0b0c0d",
        &none,
        &none,
        &only(&names.host_table)
    ));
    assert!(still_named(
        "0a0b0c0d",
        &none,
        &none,
        &only(&names.publication_table)
    ));
    let other = BundleNames::new("deadbeef");
    assert!(!still_named(
        "0a0b0c0d",
        &only("deadbeef"),
        &only(&other.host_veth),
        &BTreeSet::from([other.host_table, other.publication_table])
    ));
}
