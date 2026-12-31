//! Hardware-accelerated AES-256-GCM bulk record framing negotiated on Guest API level 9+.
//!
//! Upgraded in-band from an authenticated Noise session via `HostMessage::BulkCipher` carrying a
//! fresh 32-byte OS-random key. Separate directional 256-bit keys are derived with BLAKE2s keyed
//! by that session key and bound to the Noise handshake transcript, preventing cross-session or
//! cross-direction replay. Every record uses a 4-byte big-endian outer length prefix and carries
//! up to [`MAX_BULK_RECORD_PAYLOAD`] bytes with strict monotonic sequence counters authenticated
//! in both the 12-byte GCM nonce and the associated data.

use aes_gcm::{Aes256Gcm, KeyInit as _, Nonce, Tag, aead::AeadInOut as _};
use zeroize::Zeroizing;

use crate::{Error, resolver};

/// Outer 4-byte big-endian frame length prefix for bulk records.
pub(crate) const BULK_OUTER_HEADER: usize = 4;
const AEAD_TAG: usize = 16;
const DIR_HOST_TO_GUEST: u8 = 0x01;
const DIR_GUEST_TO_HOST: u8 = 0x02;
const H2G_DOMAIN: &[u8] = b"soma-bulk-aes256gcm-h2g-v1";
const G2H_DOMAIN: &[u8] = b"soma-bulk-aes256gcm-g2h-v1";

/// Maximum application payload accepted in one bulk encrypted record (512 KiB chunk + headers).
pub const MAX_BULK_RECORD_PAYLOAD: usize = 512 * 1024 + 8 * 1024;
/// Minimum ciphertext length (empty payload + 16-byte GCM tag).
pub(crate) const MIN_BULK_CIPHERTEXT: usize = AEAD_TAG;
/// Maximum ciphertext length (payload ceiling + 16-byte GCM tag).
pub(crate) const MAX_BULK_CIPHERTEXT: usize = MAX_BULK_RECORD_PAYLOAD + AEAD_TAG;

/// Authenticated, ordered, bidirectional AES-256-GCM bulk session.
pub(crate) struct BulkSession {
    send_cipher: Aes256Gcm,
    recv_cipher: Aes256Gcm,
    send_dir: u8,
    recv_dir: u8,
    next_send: u64,
    next_receive: u64,
    poisoned: bool,
}

impl BulkSession {
    /// Derives directional AES-256-GCM keys from `session_key` bound to the Noise `transcript`.
    pub(crate) fn new(
        session_key: &[u8; 32],
        transcript: &[u8; 32],
        is_initiator: bool,
    ) -> Result<Self, Error> {
        let h2g = derive_key(session_key, transcript, H2G_DOMAIN)?;
        let g2h = derive_key(session_key, transcript, G2H_DOMAIN)?;
        let (send_key, recv_key, send_dir, recv_dir) = if is_initiator {
            (h2g, g2h, DIR_HOST_TO_GUEST, DIR_GUEST_TO_HOST)
        } else {
            (g2h, h2g, DIR_GUEST_TO_HOST, DIR_HOST_TO_GUEST)
        };
        let send_cipher = Aes256Gcm::new((&*send_key).into());
        let recv_cipher = Aes256Gcm::new((&*recv_key).into());
        Ok(Self {
            send_cipher,
            recv_cipher,
            send_dir,
            recv_dir,
            next_send: 0,
            next_receive: 0,
            poisoned: false,
        })
    }

    /// Encrypts `payload` into a single 4-byte length-prefixed AES-256-GCM frame in one allocation.
    pub(crate) fn seal(&mut self, payload: &[u8]) -> Result<Vec<u8>, Error> {
        if self.poisoned {
            return Err(Error::SessionPoisoned);
        }
        if payload.len() > MAX_BULK_RECORD_PAYLOAD {
            return Err(Error::RecordTooLarge);
        }
        let following = self
            .next_send
            .checked_add(1)
            .ok_or(Error::SessionExhausted)?;
        let cipher_len =
            u32::try_from(payload.len() + AEAD_TAG).map_err(|_| Error::RecordTooLarge)?;
        let mut framed = Vec::with_capacity(BULK_OUTER_HEADER + payload.len() + AEAD_TAG);
        framed.extend_from_slice(&cipher_len.to_be_bytes());
        framed.extend_from_slice(payload);
        let nonce = make_nonce(self.send_dir, self.next_send);
        let aad = make_aad(cipher_len, self.next_send);
        let tag = self
            .send_cipher
            .encrypt_inout_detached(
                &nonce,
                &aad,
                (&mut framed[BULK_OUTER_HEADER..BULK_OUTER_HEADER + payload.len()]).into(),
            )
            .map_err(|_| Error::SessionExhausted)?;
        framed.extend_from_slice(tag.as_slice());
        self.next_send = following;
        Ok(framed)
    }

    /// Authenticates and decrypts `ciphertext_and_tag` in-place, returning the plaintext `Vec<u8>`.
    ///
    /// The first peer-controlled failure permanently poisons this session.
    pub(crate) fn open_in_place(&mut self, mut ciphertext: Vec<u8>) -> Result<Vec<u8>, Error> {
        if self.poisoned {
            return Err(Error::SessionPoisoned);
        }
        let len = ciphertext.len();
        if !(MIN_BULK_CIPHERTEXT..=MAX_BULK_CIPHERTEXT).contains(&len) {
            self.poisoned = true;
            return Err(Error::PeerRecordRejected);
        }
        let Ok(cipher_len) = u32::try_from(len) else {
            self.poisoned = true;
            return Err(Error::PeerRecordRejected);
        };
        let Some(following) = self.next_receive.checked_add(1) else {
            self.poisoned = true;
            return Err(Error::PeerRecordRejected);
        };
        let payload_len = len - AEAD_TAG;
        let Ok(tag_bytes): Result<[u8; AEAD_TAG], _> = ciphertext[payload_len..].try_into() else {
            self.poisoned = true;
            return Err(Error::PeerRecordRejected);
        };
        let tag = Tag::from(tag_bytes);
        let nonce = make_nonce(self.recv_dir, self.next_receive);
        let aad = make_aad(cipher_len, self.next_receive);
        if self
            .recv_cipher
            .decrypt_inout_detached(&nonce, &aad, (&mut ciphertext[..payload_len]).into(), &tag)
            .is_err()
        {
            self.poisoned = true;
            return Err(Error::PeerRecordRejected);
        }
        ciphertext.truncate(payload_len);
        self.next_receive = following;
        Ok(ciphertext)
    }
}

fn derive_key(
    session_key: &[u8; 32],
    transcript: &[u8; 32],
    domain: &[u8],
) -> Result<Zeroizing<[u8; 32]>, Error> {
    let mut input = Vec::with_capacity(transcript.len() + domain.len());
    input.extend_from_slice(transcript);
    input.extend_from_slice(domain);
    Ok(Zeroizing::new(resolver::keyed_tag(session_key, &input)?))
}

fn make_nonce(
    direction: u8,
    sequence: u64,
) -> Nonce<<Aes256Gcm as aes_gcm::aead::AeadCore>::NonceSize> {
    let mut raw = [0_u8; 12];
    raw[0] = direction;
    raw[4..12].copy_from_slice(&sequence.to_be_bytes());
    Nonce::from(raw)
}

fn make_aad(cipher_len: u32, sequence: u64) -> [u8; 12] {
    let mut aad = [0_u8; 12];
    aad[..4].copy_from_slice(&cipher_len.to_be_bytes());
    aad[4..12].copy_from_slice(&sequence.to_be_bytes());
    aad
}
