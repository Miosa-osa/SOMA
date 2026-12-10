use super::*;

fn config(public_egress: bool, shape: MachineShape) -> LaunchConfig {
    LaunchConfig {
        image: "docker.io/library/node:22".into(),
        shape,
        large: None,
        template_id: "miosa-sandbox-soma".into(),
        default_timeout_seconds: 300,
        public_egress,
        allow_unrestricted_egress: false,
        ephemeral_writeback: false,
        huge_pages: false,
        cpu_tier: None,
    }
}

fn isolated_shape() -> MachineShape {
    MachineShape::new(1, 512, 2_048).expect("shape")
}

fn connected(shape: &MachineShape) -> bool {
    shape.capabilities().network_policy()
        == Capabilities::isolated()
            .with_network_access()
            .network_policy()
}

#[test]
fn the_default_shape_gets_the_public_internet_unless_an_operator_turns_it_off() {
    let mut on = config(true, isolated_shape());
    on.apply_egress_default();
    assert!(connected(&on.shape));
    let mut off = config(false, isolated_shape());
    off.apply_egress_default();
    assert!(!connected(&off.shape), "off keeps the isolated machine");
}

/// A host like the V1 runner hosts of SOMA#56: it serves an isolated machine and nothing else.
fn isolated_only(policy: &NetworkPolicy) -> bool {
    policy == Capabilities::isolated().network_policy()
}

#[test]
fn a_default_that_needs_a_network_this_host_cannot_give_is_named_at_load() {
    let mut defaulted = config(true, isolated_shape());
    defaulted.apply_egress_default();
    assert_eq!(
        defaulted.unservable_network(isolated_only),
        Some("launch.public_egress")
    );
    assert_eq!(defaulted.unservable_network(|_| true), None);

    let mut off = config(false, isolated_shape());
    off.apply_egress_default();
    assert_eq!(off.unservable_network(isolated_only), None);

    let composed =
        isolated_shape().with_capabilities(Capabilities::isolated().with_unrestricted_network());
    assert_eq!(
        config(true, composed).unservable_network(isolated_only),
        Some("launch.shape")
    );
}

#[test]
fn a_large_shape_and_allowed_unrestricted_egress_are_checked_too() {
    let mut large = config(false, isolated_shape());
    large.large = Some(LargeShape {
        vcpu_count: DEFAULT_LARGE_VCPU_COUNT,
        memory_mib: DEFAULT_LARGE_MEMORY_MIB,
        storage_mib: DEFAULT_LARGE_STORAGE_MIB,
        public_egress: true,
    });
    assert_eq!(
        large.unservable_network(isolated_only),
        Some("launch.large.public_egress")
    );

    let mut unrestricted = config(false, isolated_shape());
    unrestricted.allow_unrestricted_egress = true;
    assert_eq!(
        unrestricted.unservable_network(isolated_only),
        Some("launch.allow_unrestricted_egress")
    );
}

#[test]
fn a_shape_with_a_network_an_operator_composed_is_not_overridden() {
    let composed =
        isolated_shape().with_capabilities(Capabilities::isolated().with_unrestricted_network());
    let mut config = config(true, composed.clone());
    config.apply_egress_default();
    assert_eq!(config.shape, composed);
}

#[test]
fn tuning_flags_default_to_false_and_parse_when_opted_in() {
    let shape = serde_json::to_value(isolated_shape()).expect("shape json");
    let base = serde_json::json!({"image": "node:22", "shape": shape, "template_id": "t"});
    let parsed: LaunchConfig = serde_json::from_value(base).expect("default launch config");
    assert!(!parsed.ephemeral_writeback && !parsed.huge_pages && !parsed.dedicated_cpu());
    let tuned = serde_json::json!({
        "image": "node:22",
        "shape": serde_json::to_value(isolated_shape()).expect("shape json"),
        "template_id": "t",
        "ephemeral_writeback": true,
        "huge_pages": true,
        "cpu_tier": "dedicated",
    });
    let parsed: LaunchConfig = serde_json::from_value(tuned).expect("tuned launch config");
    assert!(parsed.ephemeral_writeback && parsed.huge_pages && parsed.dedicated_cpu());
}
