use super::*;

#[test]
fn create_sandbox_body_defaults_tuning_off_and_forwards_opt_in() {
    let default_body: CreateSandboxBody =
        serde_json::from_str(r#"{"image":"docker.io/library/node:22"}"#).expect("valid body");
    let (_, default_req) = default_body.into_facade().expect("facade");
    assert!(
        !default_req.ephemeral_writeback()
            && !default_req.huge_pages()
            && !default_req.dedicated_cpu()
            && !default_req.keep_alive()
    );
    let shared_body: CreateSandboxBody =
        serde_json::from_str(r#"{"image":"docker.io/library/node:22","cpu_tier":"shared"}"#)
            .expect("shared body");
    let (_, shared_req) = shared_body.into_facade().expect("facade");
    assert!(!shared_req.dedicated_cpu() && !shared_req.keep_alive());
    let tuned_body: CreateSandboxBody = serde_json::from_str(
        r#"{"image":"docker.io/library/node:22","ephemeral_writeback":true,"huge_pages":true,"cpu_tier":"dedicated","keep_alive":true}"#,
    )
    .expect("tuned body");
    let (_, tuned_req) = tuned_body.into_facade().expect("facade");
    assert!(
        tuned_req.ephemeral_writeback()
            && tuned_req.huge_pages()
            && tuned_req.dedicated_cpu()
            && tuned_req.keep_alive()
    );
    let bad: CreateSandboxBody =
        serde_json::from_str(r#"{"image":"docker.io/library/node:22","cpu_tier":"bogus"}"#)
            .expect("parses");
    assert!(bad.into_facade().is_err());
}
