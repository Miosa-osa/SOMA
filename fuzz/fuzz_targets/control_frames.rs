#![no_main]

//! Decodes hostile control frames: the packets between a supervisor and its
//! jailed worker, and the requests and replies of the two host daemons.

use libfuzzer_sys::fuzz_target;
use soma_vmm::control;

fuzz_target!(|input: &[u8]| {
    let text = String::from_utf8_lossy(input);
    if let Ok(request) = control::Request::decode(&text) {
        assert_eq!(control::Request::decode(&request.encode()), Ok(request));
    }
    let _ = control::Outcome::decode(&text);

    if let Ok(request) = soma_netd::Request::decode(input) {
        assert_eq!(soma_netd::Request::decode(&request.encode()), Ok(request));
    }
    let _ = soma_netd::Reply::decode(input);
    let _ = soma_netd::TransferHeader::decode(input);

    if let Ok(request) = soma_hostd::protocol::Request::decode(input) {
        assert_eq!(
            soma_hostd::protocol::Request::decode(&request.encode()),
            Ok(request)
        );
    }
    let _ = soma_hostd::protocol::Reply::decode(input);
});
