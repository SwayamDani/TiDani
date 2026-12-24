//! Hashes used by the store.
//!
//! - File content: full BLAKE3 (32 bytes), computed by the caller over the
//!   file's bytes; [`content_hash`] is provided so every caller does the same.
//! - Chunk text: BLAKE3 keyed with a random per-index key, truncated to 8
//!   bytes (§3.1). Keying means nobody can craft two texts that collide in a
//!   given index, which matters because texts are deduplicated by this value
//!   and reads are verified against it.

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};

pub type ContentHash = [u8; 32];

/// BLAKE3 of a file's bytes.
pub fn content_hash(bytes: &[u8]) -> ContentHash {
    *blake3::hash(bytes).as_bytes()
}

#[derive(Clone)]
pub(crate) struct TextHasher {
    key: [u8; 32],
}

impl TextHasher {
    pub(crate) fn new(key: [u8; 32]) -> Self {
        TextHasher { key }
    }

    /// 64-bit keyed hash of a chunk's text, as stored in `texts.hash`.
    pub(crate) fn hash(&self, text: &str) -> i64 {
        let h = blake3::keyed_hash(&self.key, text.as_bytes());
        i64::from_le_bytes(h.as_bytes()[..8].try_into().unwrap())
    }
}

/// A fresh random key. `RandomState` is seeded from the operating system's
/// random source; several are mixed with the time and process id through
/// BLAKE3 so no extra dependency is needed.
pub(crate) fn random_key() -> [u8; 32] {
    let mut h = blake3::Hasher::new();
    for i in 0..8u64 {
        let mut s = RandomState::new().build_hasher();
        s.write_u64(i);
        h.update(&s.finish().to_le_bytes());
    }
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    h.update(&now.as_nanos().to_le_bytes());
    h.update(&std::process::id().to_le_bytes());
    *h.finalize().as_bytes()
}
