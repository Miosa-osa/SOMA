//! What a tenant can reach beyond the sandboxes it created: the host as a whole, suspensions, a
//! runner's sandboxes, and the volumes its own ended sandboxes left (SOMA#222).

#[allow(
    dead_code,
    reason = "each integration test uses a subset of the shared fixtures"
)]
mod support;

use soma::{BackendKind, InstanceId, SandboxEntry, SandboxLiveness, SandboxPhase};
use soma_api::owners::Resource;
use support::{Call, FIXTURE_INSTANCE_ID, FakeFacade, Mode, as_tenant, call};

const OWNER: &str = "wl-desktop-proof";
const OTHER: &str = "wl-edge-other";
const VOLUME: &str = "759e3025aa11bb22cc33dd44ee55ff66";
const SUSPENSION: &str = "0a1b2c3d4e5f60718293a4b5c6d7e8f9";

fn owner_of(facade: &FakeFacade, instance: &str) -> Option<String> {
    facade
        .owners
        .owner(Resource::Sandbox, instance)
        .expect("owners read")
}

#[test]
fn only_the_platform_reads_or_changes_what_the_whole_host_shares() {
    let mut facade = FakeFacade::new(Mode::Succeed);
    for (method, path, body) in [
        ("GET", "/v1/capacity", ""),
        (
            "POST",
            "/v1/prepared/prune",
            r#"{"apply":true,"keep":["node:22"]}"#,
        ),
    ] {
        let (status, answer) = call(&mut facade, &as_tenant(OWNER, method, path, body));
        assert_eq!(status, 403, "{method} {path}: {answer}");
        assert_eq!(answer["error"]["code"], "platform_only");
    }
    assert!(facade.calls.is_empty(), "nothing was read for the refusals");

    let prewarm = as_tenant(OWNER, "PUT", "/v1/prewarm", r#"{"targets":[]}"#);
    let request = soma_api::Request::read_from(&mut prewarm.as_bytes()).expect("parses");
    assert_eq!(soma_api::handle_prewarm(&request).status, 403);
}

#[test]
fn a_suspension_is_absent_to_another_tenant_and_its_resume_belongs_to_its_own() {
    let mut facade = FakeFacade::new(Mode::Succeed);
    facade.suspended_for = Some(OWNER);
    let path = format!("/v1/suspensions/{SUSPENSION}");
    let resume = format!("{path}/resume");
    for (method, path) in [("POST", &resume), ("DELETE", &path)] {
        let (status, body) = call(&mut facade, &as_tenant(OTHER, method, path, ""));
        assert_eq!(status, 404, "{method} {path}: {body}");
        assert_eq!(body["error"]["code"], "suspension_not_found");
    }
    assert_eq!(facade.suspended_for, Some(OWNER), "nothing was changed");

    let (status, body) = call(&mut facade, &as_tenant(OWNER, "POST", &resume, ""));
    assert_eq!(status, 201, "{body}");
    let resumed = body["result"]["instance_id"].as_str().expect("an identity");
    assert_eq!(owner_of(&facade, resumed).as_deref(), Some(OWNER));

    // The answer was lost, so it is asked again. "Not found" alone reads as if all were gone.
    let (status, body) = call(&mut facade, &as_tenant(OWNER, "POST", &resume, ""));
    assert_eq!(status, 404, "{body}");
    let said = body["error"]["message"].as_str().expect("a message");
    assert!(said.contains("may be running"), "{said}");
}

#[test]
fn a_create_that_names_a_running_sandbox_no_tenant_owns_never_owns_it() {
    let runners = SandboxEntry::new(
        InstanceId::new(FIXTURE_INSTANCE_ID).expect("fixture identity is canonical"),
        SandboxPhase::Active,
        BackendKind::LinuxKvm,
        None,
        SandboxLiveness::Live,
    );
    let mut facade = FakeFacade::new(Mode::Succeed).holding(vec![runners]);
    let create = format!(r#"{{"image":"node:22","instance_id":"{FIXTURE_INSTANCE_ID}"}}"#);

    let (status, body) = call(
        &mut facade,
        &as_tenant(OTHER, "POST", "/v1/sandboxes", &create),
    );

    assert_eq!(status, 409, "{body}");
    assert!(!facade.calls.contains(&Call::Launch));
    assert_eq!(owner_of(&facade, FIXTURE_INSTANCE_ID), None);
}

#[test]
fn a_volume_outlives_the_record_of_the_sandbox_that_used_it() {
    let mut facade = FakeFacade::new(Mode::Succeed);
    let body = |tenant: &str| {
        format!(
            r#"{{"operation_id":"{SUSPENSION}","instance_id":"{FIXTURE_INSTANCE_ID}","volume_id":"{VOLUME}","request_fingerprint":"{SUSPENSION}{SUSPENSION}","size_class_gib":10,"generation_id":"{SUSPENSION}{SUSPENSION}","tenant":"{tenant}"}}"#
        )
    };
    let attach = as_tenant(OWNER, "POST", "/v1/volumes/attach", &body(OWNER));
    assert_eq!(call(&mut facade, &attach).0, 200);
    // The sweep released the ended sandbox's record, and its owner with it.
    facade
        .owners
        .forget(Resource::Sandbox, FIXTURE_INSTANCE_ID)
        .expect("forgotten");

    let theirs = as_tenant(OTHER, "POST", "/v1/volumes/destroy", &body(OTHER));
    assert_eq!(call(&mut facade, &theirs).0, 404);
    let mine = as_tenant(OWNER, "POST", "/v1/volumes/destroy", &body(OWNER));
    let (status, answer) = call(&mut facade, &mine);
    assert_eq!(status, 200, "{answer}");
}

#[test]
fn the_record_sweep_never_takes_the_owner_of_a_sandbox_that_is_starting_again() {
    let mut facade = FakeFacade::new(Mode::Succeed);
    facade.swept_while_launching = true;
    let create = format!(r#"{{"image":"node:22","instance_id":"{FIXTURE_INSTANCE_ID}"}}"#);

    let (status, _) = call(
        &mut facade,
        &as_tenant(OWNER, "POST", "/v1/sandboxes", &create),
    );

    assert_eq!(status, 201);
    assert_eq!(
        owner_of(&facade, FIXTURE_INSTANCE_ID).as_deref(),
        Some(OWNER)
    );
}

#[cfg(unix)]
#[test]
fn a_tunnel_to_another_tenants_busy_sandbox_reads_as_absent() {
    use std::io::{Read as _, Write as _};

    // No sandbox may hold a tunnel, so every one of them is at its limit.
    let tunnels = soma_api::tunnel::TunnelTable::new(soma_api::tunnel::TunnelPolicy {
        per_sandbox: 0,
        ..Default::default()
    });
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let address = listener.local_addr().expect("address");
    std::thread::spawn(move || {
        soma_api::serve_with_tunnels(
            &listener,
            || Ok::<_, soma_api::ApiError>(FakeFacade::new(Mode::Succeed)),
            &soma_api::CreateAdmission::new(std::num::NonZeroUsize::MIN),
            &tunnels,
            soma_version::Build::unknown(),
        )
    });
    let mut stream = std::net::TcpStream::connect(address).expect("connect");
    let request = format!(
        "GET /v1/sandboxes/{FIXTURE_INSTANCE_ID}/tunnel/9223 HTTP/1.1\r\nx-soma-tenant: {OTHER}\r\n\
         connection: Upgrade\r\nupgrade: soma-tunnel\r\n\r\n"
    );
    stream.write_all(request.as_bytes()).expect("request");
    let mut answer = String::new();
    stream.read_to_string(&mut answer).expect("answer");
    assert!(answer.starts_with("HTTP/1.1 404 "), "{answer}");
}
