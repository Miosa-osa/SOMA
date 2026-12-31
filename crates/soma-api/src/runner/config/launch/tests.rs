use super::*;

fn config(public_egress: bool, shape: MachineShape) -> LaunchConfig {
    LaunchConfig {
        image: "docker.io/library/node:22".into(),
        image_generations: BTreeMap::new(),
        shape,
        small: None,
        medium: None,
        large: None,
        template_id: "miosa-sandbox-soma".into(),
        default_timeout_seconds: 300,
        public_egress,
        allow_unrestricted_egress: false,
        ephemeral_writeback: true,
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
        image: None,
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
fn ephemeral_writeback_defaults_true_and_remains_configurable() {
    let shape = serde_json::to_value(isolated_shape()).expect("shape json");
    let base = serde_json::json!({"image": "node:22", "shape": shape, "template_id": "t"});
    let parsed: LaunchConfig = serde_json::from_value(base).expect("default launch config");
    assert!(parsed.ephemeral_writeback);
    assert!(!parsed.huge_pages && parsed.cpu_tier() == soma::CpuTier::Shared);
    assert!(parsed.validate().is_ok());

    let explicit_off = serde_json::json!({
        "image": "node:22",
        "shape": serde_json::to_value(isolated_shape()).expect("shape json"),
        "template_id": "t",
        "ephemeral_writeback": false,
        "huge_pages": true,
        "cpu_tier": "dedicated",
    });
    let parsed: LaunchConfig = serde_json::from_value(explicit_off).expect("explicit config");
    assert!(
        !parsed.ephemeral_writeback
            && parsed.huge_pages
            && parsed.cpu_tier() == soma::CpuTier::Dedicated
    );
    assert!(parsed.validate().is_ok());

    let eco = serde_json::json!({
        "image": "node:22",
        "shape": serde_json::to_value(isolated_shape()).expect("shape json"),
        "template_id": "t",
        "cpu_tier": "eco",
    });
    let parsed_eco: LaunchConfig = serde_json::from_value(eco).expect("eco config");
    assert_eq!(parsed_eco.cpu_tier(), soma::CpuTier::Eco);
    assert!(!parsed_eco.cpu_tier().is_dedicated());
    assert!(parsed_eco.validate().is_ok());

    let bogus = serde_json::json!({
        "image": "node:22",
        "shape": serde_json::to_value(isolated_shape()).expect("shape json"),
        "template_id": "t",
        "cpu_tier": "bogus",
    });
    let parsed_bogus: LaunchConfig = serde_json::from_value(bogus).expect("bogus parses");
    assert!(parsed_bogus.validate().is_err());
}

#[test]
fn image_generations_maps_oci_aliases_and_rejects_unmapped_images() {
    let mut cfg = config(false, isolated_shape());
    cfg.image_generations.insert(
        "ubuntu:24.04".into(),
        "docker.io/library/miosa-ubuntu-2404:latest".into(),
    );
    cfg.image_generations.insert(
        "ubuntu:noble".into(),
        "docker.io/library/miosa-ubuntu-2404:latest".into(),
    );
    cfg.image_generations.insert(
        "ubuntu:latest".into(),
        "docker.io/library/miosa-ubuntu-2404:latest".into(),
    );
    assert_eq!(
        cfg.resolve_image("ubuntu:24.04"),
        Some("docker.io/library/miosa-ubuntu-2404:latest")
    );
    assert_eq!(
        cfg.resolve_image("docker.io/library/ubuntu:24.04"),
        Some("docker.io/library/miosa-ubuntu-2404:latest")
    );
    assert_eq!(
        cfg.resolve_image("ubuntu:noble"),
        Some("docker.io/library/miosa-ubuntu-2404:latest")
    );
    assert_eq!(
        cfg.resolve_image("node:22"),
        Some("docker.io/library/node:22")
    );
    assert_eq!(cfg.resolve_image("python:3.12"), None);
}

#[test]
fn sized_and_large_image_overrides_validate_and_resolve() {
    let shape = serde_json::to_value(isolated_shape()).expect("shape json");
    let valid = serde_json::json!({
        "image": "soma-default:G10-v12",
        "shape": shape,
        "template_id": "t",
        "medium": {
            "image": "soma-default:G20-v12",
            "vcpu_count": 4,
            "memory_mib": 8192,
            "storage_mib": 20480,
            "public_egress": true
        },
        "large": {
            "image": "soma-default:G40-v12",
            "vcpu_count": 8,
            "memory_mib": 16384,
            "storage_mib": 40960,
            "public_egress": true
        }
    });
    let parsed: LaunchConfig = serde_json::from_value(valid).expect("valid config");
    assert!(parsed.validate().is_ok());
    assert_eq!(
        parsed.large.as_ref().and_then(LargeShape::image),
        Some("soma-default:G40-v12")
    );
    assert_eq!(
        parsed.resolve_size_image("soma-default:G40-v12", Some("soma-default:G40-v12")),
        Some("soma-default:G40-v12")
    );
    assert_eq!(
        parsed.resolve_size_image("alpine:3.20", Some("soma-default:G40-v12")),
        None
    );

    let bad = serde_json::json!({
        "image": "soma-default:G10-v12",
        "shape": serde_json::to_value(isolated_shape()).expect("shape json"),
        "template_id": "t",
        "large": { "image": "" }
    });
    let parsed_bad: LaunchConfig = serde_json::from_value(bad).expect("parses before validate");
    assert!(parsed_bad.validate().is_err());
}
