//! The processor a Suspension is bound to.

use std::{fs, io};

use sha2::{Digest as _, Sha256};
use soma_hostd::HostProfileDigest;

/// The processor this host restores on: a Suspension's vCPU state is only valid on the same one.
///
/// It is the processor as the kernel reports it, features included. A kernel or microcode update
/// can change that on the same processor, and the state may then rely on a feature that is gone,
/// so what was suspended before such an update is refused like that of another processor.
///
/// # Errors
///
/// Returns the failure to read it. A digest of nothing, sealed into a header, would refuse every
/// resume of that Suspension as one of another host.
pub(super) fn host_profile() -> io::Result<HostProfileDigest> {
    profile_of(&fs::read_to_string("/proc/cpuinfo")?)
}

fn profile_of(cpuinfo: &str) -> io::Result<HostProfileDigest> {
    let mut hash = Sha256::new();
    hash.update(b"soma.suspension.host-profile.v1\0");
    let mut described = false;
    // The first processor's identity and features; every processor of one host agrees on them.
    for line in cpuinfo.lines().take_while(|line| !line.is_empty()) {
        let key = line.split(':').next().unwrap_or("").trim();
        if matches!(
            key,
            "vendor_id" | "cpu family" | "model" | "model name" | "flags"
        ) {
            hash.update(line.as_bytes());
            hash.update(b"\n");
            described = true;
        }
    }
    if !described {
        return Err(io::Error::other("/proc/cpuinfo describes no processor"));
    }
    let digest: [u8; 32] = hash.finalize().into();
    // A SHA-256 digest is never all zero, so the identity is always valid.
    Ok(HostProfileDigest::new(digest).unwrap_or_else(|_| unreachable!("sha256 digest is nonzero")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_processor_that_could_not_be_read_has_no_profile() {
        profile_of("").expect_err("nothing was read");
        profile_of("processor\t: 0\n").expect_err("nothing identifies it");
        let read = |model| profile_of(&format!("processor\t: 0\nmodel\t: {model}\n"));
        assert_ne!(read(1).expect("one"), read(2).expect("another"));
    }
}
