//! The create options this runner has no way to apply.

use super::{params::CreateParams, tests::launch};

/// These were answered `201` for a sandbox with no program started and nothing installed.
#[test]
fn an_option_no_create_here_applies_is_refused_by_name() {
    for (name, value) in [
        ("install", r#""npm ci""#),
        ("install_command", r#""npm ci""#),
        ("start_command", r#""npm start""#),
        ("port", "3000"),
        ("storage_profile", r#""durable""#),
        ("region", r#""us""#),
        ("workdir", r#""/workspace""#),
        ("tags", r#"["a"]"#),
        ("metadata", r#"{"a":"b"}"#),
        ("disk_mb", "9999"),
        ("disk_size_mb", "9999"),
    ] {
        let body = format!(r#"{{"{name}":{value}}}"#);
        let refused = CreateParams::parse(body.as_bytes(), 3_600, &launch(), true)
            .expect_err("an option that would be ignored");
        assert_eq!(refused.status, 400, "{name}");
        assert_eq!(refused.code, "RUNNER_UNSUPPORTED_REQUEST", "{name}");
        assert!(
            refused.message.contains(&format!("`{name}`")),
            "the answer names the option: {}",
            refused.message
        );
    }
}

#[test]
fn an_option_left_empty_asks_for_nothing() {
    let body = br#"{"install":false,"install_command":"","start_command":null,"port":null,"storage_profile":"","region":null,"workdir":"","tags":[],"metadata":{},"disk_mb":null}"#;
    assert!(CreateParams::parse(body, 3_600, &launch(), true).is_ok());
}

/// The size every sandbox of this runner gets is applied, whoever states it.
#[test]
fn a_disk_of_the_size_the_sandbox_gets_is_not_refused() {
    let disk = launch().shape.storage_mib();
    for name in ["disk_mb", "disk_size_mb"] {
        let body = format!(r#"{{"{name}":{disk}}}"#);
        assert!(
            CreateParams::parse(body.as_bytes(), 3_600, &launch(), true).is_ok(),
            "{name}"
        );
    }
}
