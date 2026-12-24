//! A worker that is not the one this release installed is refused on its first packet.

use super::*;

/// A worker file from another release would read this broker's packets under another layout, so
/// it is refused on its first packet, however good its jail is.
#[test]
fn a_worker_from_another_release_is_refused_before_anything_is_asked_of_it() {
    let jailed = valid_report().encode();
    let stated = |protocol: u16| {
        soma_vmm::control::WorkerIdentity {
            protocol,
            ..soma_vmm::control::WorkerIdentity::of(&soma_version::Build::unknown())
        }
        .encode()
    };
    let unpaired = [
        // A worker built before it stated what it was.
        jailed.clone(),
        format!(
            "{jailed}{}",
            stated(soma_vmm::control::CONTROL_PROTOCOL_VERSION + 1)
        ),
        format!("{jailed}vmm_control=3\nvmm_release=0.0.1\nvmm_build=unknown\n"),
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
