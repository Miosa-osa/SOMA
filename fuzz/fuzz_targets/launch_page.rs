#![no_main]

//! Parses a hostile launch page and a hostile launch network identity.
//!
//! The page ends in a digest over its own fields, so each input is parsed as
//! given and again with its header and digest corrected, which reaches the
//! field checks behind them.

use blake2::{Blake2s256, Digest as _};
use libfuzzer_sys::fuzz_target;
use soma_guest::{
    FORK_LAUNCH_PAGE_SCHEMA_VERSION, GuestLaunchMaterial, LAUNCH_PAGE_SCHEMA_VERSION,
    LAUNCH_PAGE_SIZE, LaunchNetwork,
};

const DOMAIN: &[u8; 16] = b"SOMA-LAUNCH-PAGE";
const AUTH_PROFILE: u16 = 1;
/// Everything before the network identity: domain, versions, identities, and secrets.
const FIXED_PREFIX: usize = 16 + 2 + 2 + 32 + 16 + 16 + 32 + 32 + 64;
const RESPONDER_SIZE: usize = 32;
const FORK_SOURCE_SIZE: usize = 16;
const DIGEST_SIZE: usize = 32;

fuzz_target!(|input: &[u8]| {
    if let Some(raw) = input.first_chunk::<{ LaunchNetwork::WIRE_SIZE }>()
        && let Ok(network) = LaunchNetwork::from_bytes(raw)
    {
        assert_eq!(&network.to_bytes(), raw);
    }

    let mut page = [0_u8; LAUNCH_PAGE_SIZE];
    let copied = input.len().min(LAUNCH_PAGE_SIZE);
    page[..copied].copy_from_slice(&input[..copied]);
    parse(page);

    let fork = input.last().is_some_and(|byte| byte & 1 == 1);
    let version = if fork {
        FORK_LAUNCH_PAGE_SCHEMA_VERSION
    } else {
        LAUNCH_PAGE_SCHEMA_VERSION
    };
    let digest_at = FIXED_PREFIX
        + LaunchNetwork::WIRE_SIZE
        + RESPONDER_SIZE
        + if fork { FORK_SOURCE_SIZE } else { 0 };
    page[..16].copy_from_slice(DOMAIN);
    page[16..18].copy_from_slice(&version.to_be_bytes());
    page[18..20].copy_from_slice(&AUTH_PROFILE.to_be_bytes());
    let digest = Blake2s256::digest(&page[..digest_at]);
    page[digest_at..digest_at + DIGEST_SIZE].copy_from_slice(&digest);
    page[digest_at + DIGEST_SIZE..].fill(0);
    parse(page);
});

/// The page carries bearer secrets, so it is wiped whatever the parser decided.
fn parse(mut page: [u8; LAUNCH_PAGE_SIZE]) {
    let _ = GuestLaunchMaterial::take_from_page(&mut page);
    assert!(page.iter().all(|byte| *byte == 0));
}
