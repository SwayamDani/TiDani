//! Term hashing. Both functions are fully specified so any implementation on
//! any platform gives the same bytes.

use hmac::{Hmac, Mac};
use sha2::Sha256;

/// Keyed term hash: `HMAC-SHA-256(key, utf8(term))` (RFC 2104, FIPS 198-1),
/// truncated to the first 16 bytes of the 32-byte tag. The term is hashed as
/// given: callers pass an already-tokenised term. Any key length is accepted
/// (keys longer than 64 bytes are hashed first, as RFC 2104 says). This is
/// what leaves the device.
pub fn keyed_hash(key: &[u8], term: &str) -> [u8; 16] {
    let mut out = [0u8; 16];
    if let Ok(mut mac) = Hmac::<Sha256>::new_from_slice(key) {
        mac.update(term.as_bytes());
        let tag = mac.finalize().into_bytes();
        out.copy_from_slice(&tag[..16]);
    }
    out
}

/// The first 8 bytes of [`keyed_hash`] read as a big-endian integer.
pub fn keyed_hash64(key: &[u8], term: &str) -> u64 {
    let h = keyed_hash(key, term);
    u64::from_be_bytes([h[0], h[1], h[2], h[3], h[4], h[5], h[6], h[7]])
}

/// Unkeyed stable 64-bit hash for local bookkeeping: FNV-1a, 64-bit
/// (offset basis `0xcbf29ce484222325`, prime `0x100000001b3`) over the bytes.
/// Not for anything that leaves the device: it is trivially invertible.
pub fn stable_hash64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// [`stable_hash64`] of the UTF-8 bytes of a term.
pub fn term_hash64(term: &str) -> u64 {
    stable_hash64(term.as_bytes())
}
