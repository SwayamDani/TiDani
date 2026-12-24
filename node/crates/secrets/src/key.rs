//! The key type and its derivations.

use ring::hkdf;
use ring::rand::{SecureRandom, SystemRandom};
use zeroize::{Zeroize, Zeroizing};

/// The labels the stores derive their keys with. A label names one use; a new use gets a new
/// label, never an existing one.
pub mod purpose {
    /// SQLCipher key of the index database (`index.db`, its WAL).
    pub const INDEX_DB: &str = "index.db/sqlcipher";
    /// Root of the vector files' keys; each file set mixes in its own random salt.
    pub const VECTORS: &str = "index/vectors";
    /// SQLCipher key of the tabular registry.
    pub const TABULAR_REGISTRY: &str = "tabular/registry/sqlcipher";
    /// DuckDB `ENCRYPTION_KEY` of the tabular store.
    pub const TABULAR_DUCKDB: &str = "tabular/duckdb";
    /// AEAD key of the access log's records.
    pub const ACCESS_LOG: &str = "access.log/aead";
    /// AES-256-GCM key of the Google Drive sync state (`gdrive.state`).
    pub const GDRIVE_STATE: &str = "gdrive/state/aead";
}

/// Why a key could not be made or read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyError {
    /// The OS gave no randomness.
    NoRandomness,
    /// Not 32 bytes of base64url.
    Malformed,
}

impl std::fmt::Display for KeyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            KeyError::NoRandomness => write!(f, "the operating system gave no randomness"),
            KeyError::Malformed => write!(f, "the stored key is not 32 bytes of base64url"),
        }
    }
}

impl std::error::Error for KeyError {}

/// A 256-bit key. Zeroed when dropped; its `Debug` prints nothing of it; it has no
/// `Serialize`, `Display` or `PartialEq` (no accidental logging, no timing-leaky comparison).
#[derive(Clone)]
pub struct StoreKey(Zeroizing<[u8; 32]>);

impl std::fmt::Debug for StoreKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("StoreKey(..)")
    }
}

const HKDF_SALT: &[u8] = b"tidani node storage key v1";

struct Len32;
impl hkdf::KeyType for Len32 {
    fn len(&self) -> usize {
        32
    }
}

impl StoreKey {
    /// A new random key.
    pub fn generate() -> Result<StoreKey, KeyError> {
        let mut k = Zeroizing::new([0u8; 32]);
        SystemRandom::new().fill(&mut k[..]).map_err(|_| KeyError::NoRandomness)?;
        Ok(StoreKey(k))
    }

    /// A key from its bytes (the caller's copy is its own to zero).
    pub fn from_bytes(bytes: [u8; 32]) -> StoreKey {
        StoreKey(Zeroizing::new(bytes))
    }

    /// The key that `label` uses (HKDF-SHA256, fixed salt, `label` as the info).
    pub fn derive(&self, label: &str) -> StoreKey {
        self.derive_with(label, &[])
    }

    /// The key that `label` uses for one object identified by `salt` (a file set's random
    /// salt): HKDF-SHA256 with `label` and `salt` both in the info.
    pub fn derive_with(&self, label: &str, salt: &[u8]) -> StoreKey {
        let prk = hkdf::Salt::new(hkdf::HKDF_SHA256, HKDF_SALT).extract(&self.0[..]);
        let len = (label.len() as u32).to_be_bytes();
        let info: [&[u8]; 4] = [&len, label.as_bytes(), b"\0", salt];
        let mut out = Zeroizing::new([0u8; 32]);
        // Cannot fail: 32 bytes is far below HKDF-SHA256's 255 * 32 limit.
        if let Ok(okm) = prk.expand(&info, Len32) {
            let _ = okm.fill(&mut out[..]);
        }
        StoreKey(out)
    }

    /// The raw bytes, for a cipher.
    pub fn expose(&self) -> &[u8; 32] {
        &self.0
    }

    /// Lower-case hex, for SQLCipher's raw-key form and DuckDB's `ENCRYPTION_KEY`. Zeroed
    /// when dropped; build the statement in a `Zeroizing<String>` too.
    pub fn hex(&self) -> Zeroizing<String> {
        const D: &[u8; 16] = b"0123456789abcdef";
        let mut s = Zeroizing::new(String::with_capacity(64));
        for b in self.0.iter() {
            s.push(D[(b >> 4) as usize] as char);
            s.push(D[(b & 15) as usize] as char);
        }
        s
    }

    /// SQLCipher's raw-key pragma (`PRAGMA key = "x'<64 hex>'"`): the key is used as is, with
    /// no PBKDF2 (it is already 256 random bits), and the database's own salt in its header.
    pub fn sqlcipher_pragma(&self) -> Zeroizing<String> {
        let hex = self.hex();
        let mut s = Zeroizing::new(String::with_capacity(80));
        s.push_str("PRAGMA key = \"x'");
        s.push_str(&hex);
        s.push_str("'\";");
        s
    }

    /// base64url without padding (the keystore's and the handoff's form).
    pub fn encode(&self) -> Zeroizing<String> {
        use base64::Engine;
        Zeroizing::new(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(&self.0[..]))
    }

    /// The inverse of [`StoreKey::encode`] (padding optional, surrounding space ignored).
    pub fn decode(text: &str) -> Result<StoreKey, KeyError> {
        use base64::Engine;
        let t = text.trim().trim_end_matches('=');
        let mut raw = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(t).map_err(|_| KeyError::Malformed)?;
        if raw.len() != 32 {
            raw.zeroize();
            return Err(KeyError::Malformed);
        }
        let mut k = Zeroizing::new([0u8; 32]);
        k.copy_from_slice(&raw);
        raw.zeroize();
        Ok(StoreKey(k))
    }

    /// Constant-time equality (tests and the keystore's read-back check).
    pub fn same_as(&self, other: &StoreKey) -> bool {
        // No early exit: every byte is compared.
        self.0.iter().zip(other.0.iter()).fold(0u8, |acc, (a, b)| acc | (a ^ b)) == 0
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn derived_keys_differ_per_label_and_salt_and_are_stable() {
        let k = StoreKey::from_bytes([7; 32]);
        let a = k.derive(purpose::INDEX_DB);
        let b = k.derive(purpose::TABULAR_REGISTRY);
        assert!(!a.same_as(&b));
        assert!(a.same_as(&k.derive(purpose::INDEX_DB)));
        assert!(!k.derive_with(purpose::VECTORS, b"s1").same_as(&k.derive_with(purpose::VECTORS, b"s2")));
        // A label cannot be confused with another label plus a salt.
        assert!(!k.derive_with("ab", b"c").same_as(&k.derive_with("a", b"bc")));
        assert!(!a.same_as(&k), "a derived key is never the master key");
    }

    #[test]
    fn encode_decode_round_trip_and_bad_input() {
        let k = StoreKey::generate().unwrap();
        let back = StoreKey::decode(&k.encode()).unwrap();
        assert!(k.same_as(&back));
        assert!(matches!(StoreKey::decode("abc"), Err(KeyError::Malformed)));
        assert!(StoreKey::decode("not base64 !").is_err());
    }

    #[test]
    fn debug_prints_no_key_material() {
        let k = StoreKey::from_bytes([0xab; 32]);
        let d = format!("{k:?}");
        assert_eq!(d, "StoreKey(..)");
        assert!(!d.contains("ab"));
    }

    #[test]
    fn sqlcipher_pragma_is_the_raw_key_form() {
        let k = StoreKey::from_bytes([0x0f; 32]);
        let p = k.sqlcipher_pragma();
        assert_eq!(p.as_str(), format!("PRAGMA key = \"x'{}'\";", "0f".repeat(32)));
    }
}
