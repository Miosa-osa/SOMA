use super::*;

fn identity() -> LaunchIdentity {
    let instance = soma::InstanceId::new("89db112753324c3e890ef78b74381aa5").expect("instance");
    LaunchIdentity::derive(&instance).expect("identity")
}

/// A request that asked for nothing is answered with nothing, not with a lease attempt.
#[test]
fn a_request_for_no_egress_never_reaches_a_broker() {
    let identity = identity();
    for policy in [NetworkPolicy::isolated(), NetworkPolicy::runtime_default()] {
        let mut egress =
            Egress::claim(None, &policy, identity, (true, false)).expect("no egress requested");
        assert!(matches!(egress, Egress::Declined));
        assert!(egress.attachment(false).is_none());
        assert!(egress.pending_activation().is_none());
        assert_eq!(egress.release(), Released::NothingHeld);
        // The guest still repairs an interface, so it is still given launch values, and they
        // name the identifier this machine was built with.
        let launch = egress.launch(identity).expect("link-down values");
        assert_eq!(launch.vsock_cid(), identity.guest_cid);
    }
}

/// A request that needs egress on a host with no broker is refused, never quietly served.
#[test]
fn egress_without_a_broker_is_unsupported_rather_than_a_placeholder() {
    let policy = NetworkPolicy::new(
        EgressPolicy::PublicInternet,
        soma::DnsPolicy::System,
        Vec::new(),
    )
    .expect("policy");
    assert_eq!(
        Egress::claim(None, &policy, identity(), (true, false)).err(),
        Some(BackendFailureKind::Unsupported)
    );
}

/// A failure of the broker's own is never told to the caller as a fault of its request.
#[test]
fn only_a_refusal_of_the_request_itself_is_a_rejected_workload() {
    use soma_netd::{Error, IntentRejection, Step, error_code};

    let kind = |error: &Error| kind_for(ClientError::Refused(error_code(error)));
    let errno = 17;
    let step = Step::AddRoute;
    for broken in [
        Error::InvalidProfile("another than this broker serves"),
        Error::Kernel { step, errno },
        Error::LedgerCorrupt,
        Error::InvalidState("published endpoints unowned"),
    ] {
        assert_eq!(kind(&broken), BackendFailureKind::Unavailable, "{broken}");
    }
    let full = kind(&Error::PoolExhausted);
    assert_eq!(full, BackendFailureKind::CapacityExhausted);
    for refused in [
        Error::InvalidIntent(IntentRejection::ResolverProtected),
        Error::PortUnavailable,
        Error::ReplayMismatch,
        Error::Unauthorized("peer capability"),
    ] {
        assert_eq!(kind(&refused), BackendFailureKind::WorkloadRejected);
    }
}

/// A windowed machine on a host with no broker is refused: serving it as the bundle-free
/// denied machine would hide that it can never be opened.
#[test]
fn a_windowed_machine_without_a_broker_is_unsupported_not_declined() {
    let denied = NetworkPolicy::isolated();
    assert_eq!(
        Egress::claim(None, &denied, identity(), (true, true)).err(),
        Some(BackendFailureKind::Unsupported)
    );
    // The same request unwindowed is the bundle-free denied machine it always was.
    assert!(matches!(
        Egress::claim(None, &denied, identity(), (true, false)),
        Ok(Egress::Declined)
    ));
}
