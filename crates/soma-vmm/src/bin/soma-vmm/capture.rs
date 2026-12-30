//! The one request of a worker that was built to capture a Generation.
//!
//! Such a worker holds a kernel and no snapshot, and never gets an Instance. It boots what an
//! image contains, keeps the startup filter until it leaves, and leaves after one answer.

use soma_jail::DescriptorManifest;
use soma_vmm::{
    SourceMachine,
    control::{MAX_REQUEST_BYTES, Reply, Request},
    sandbox::SourceOutputs,
};

use crate::{channel::Channel, exit};

/// Longest reason sent back; the console file has the rest.
const MAX_REASON_BYTES: usize = 1024;

/// Serves the one capture this worker exists for, and returns its exit status.
pub fn serve(control: &Channel, manifest: &DescriptorManifest) -> i32 {
    let Some(source) = SourceMachine::adopt(manifest) else {
        return exit::NO_MANIFEST;
    };
    let mut buffer = vec![0u8; MAX_REQUEST_BYTES];
    let (count, descriptors) = match control.receive(&mut buffer) {
        Ok((0, _)) | Err(_) => return exit::SUPERVISOR_GONE,
        Ok(packet) => packet,
    };
    let captured = match Request::decode(&String::from_utf8_lossy(&buffer[..count])) {
        Ok(Request::Capture(generation)) => {
            SourceOutputs::from_descriptors(&generation, descriptors)
                .ok_or_else(|| "invalid capture descriptor count".to_owned())
                .and_then(|outputs| source.capture(&generation, outputs))
        }
        Ok(_) => Err("this worker only captures".to_owned()),
        Err(error) => Err(error.to_string()),
    };
    match captured {
        Ok(()) => control.send(&Reply::Captured.encode()),
        Err(reason) => {
            let end = reason.floor_char_boundary(MAX_REASON_BYTES);
            control.send(&Reply::Rejected(&reason[..end]).encode());
        }
    }
    exit::OK
}
