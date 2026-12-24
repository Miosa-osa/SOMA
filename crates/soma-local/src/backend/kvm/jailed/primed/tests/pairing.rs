//! A worker that is not the one this release installed is refused on its first packet.

use super::*;

/// A worker file from another release would read this broker's packets under another layout, so
/// it is refused on its first packet, however good its jail is.
#[test]
fn a_worker_from_another_release_is_refused_before_anything_is_asked_of_it() {
    let jailed = valid_report().encode();
    let installed = soma_vmm::control::WorkerIdentity::of(&soma_version::Build::unknown());
    let another_protocol = soma_vmm::control::WorkerIdentity {
        protocol: installed.protocol + 1,
        ..installed.clone()
    };
    // Differs in its release alone, so nothing but the release can refuse it.
    let another_release = soma_vmm::control::WorkerIdentity {
        release: "0.0.1".to_owned(),
        ..installed
    };
    let unpaired = [
        // A worker built before it stated what it was.
        jailed.clone(),
        format!("{jailed}{}", another_protocol.encode()),
        format!("{jailed}{}", another_release.encode()),
    ];
    for packet in unpaired {
        let (supervisor, far) = ControlSocket::pair().expect("pair");
        let worker = thread::spawn(move || {
            let socket = ControlSocket::adopt(far);
            socket.send(&packet).expect("first packet");
            if let Ok(packet) = socket.receive(MAX_REQUEST_BYTES, Duration::from_millis(200)) {
                assert!(
                    matches!(Request::decode(&packet), Ok(Request::Shutdown(_))),
                    "an unpaired worker must never receive {packet}"
                );
            }
        });
        let err = prepare_socket(supervisor, test_generation(None), "soma-prewarm-unpaired").err();
        assert_eq!(err, Some(BackendFailureKind::Unavailable));
        worker.join().expect("worker exits");
    }
}
