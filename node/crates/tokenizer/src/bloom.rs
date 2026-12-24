//! Bloom filter over keyed term hashes, with a stable wire format.
//!
//! Wire format (all integers little-endian):
//!
//! | bytes | meaning |
//! |---|---|
//! | 0 | format version, currently 1 |
//! | 1 | hash count `k`, 1..=32 |
//! | 2..6 | bit count `m` (u32), at least 1 |
//! | 6.. | exactly `ceil(m / 8)` bytes of bits; bit `i` is `byte[i / 8] & (1 << (i % 8))`; padding bits are zero |
//!
//! Probing: with the 16-byte keyed hash `h` of a term, `h1` is bytes 0..8 and
//! `h2` bytes 8..16, each big-endian u64, with `h2` made odd (`h2 | 1`).
//! Probe `i` (0-based, `i < k`) is bit `(h1 + i * h2) mod 2^64 mod m`.

use crate::hash::keyed_hash;

/// Current wire-format version (byte 0).
pub const BLOOM_FORMAT_VERSION: u8 = 1;
/// Length of the header in bytes.
pub const BLOOM_HEADER_LEN: usize = 6;
/// Largest accepted hash count.
const MAX_K: u8 = 32;

/// Why a serialised filter was rejected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BloomError {
    /// Fewer than [`BLOOM_HEADER_LEN`] bytes.
    TooShort,
    /// The version byte is not one this build understands.
    UnknownVersion(u8),
    /// Hash count of zero or above 32.
    BadHashCount(u8),
    /// Bit count of zero.
    BadBitCount,
    /// The body is not exactly `ceil(m / 8)` bytes.
    BadLength,
}

impl core::fmt::Display for BloomError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::TooShort => write!(f, "bloom filter shorter than its header"),
            Self::UnknownVersion(v) => write!(f, "unknown bloom format version {v}"),
            Self::BadHashCount(k) => write!(f, "bad bloom hash count {k}"),
            Self::BadBitCount => write!(f, "bloom bit count is zero"),
            Self::BadLength => write!(f, "bloom body length does not match its bit count"),
        }
    }
}

impl std::error::Error for BloomError {}

/// An in-memory Bloom filter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bloom {
    bits: Vec<u8>,
    m: u32,
    k: u8,
}

fn probes(hash: &[u8; 16], m: u32, k: u8) -> impl Iterator<Item = u64> {
    let mut a = [0u8; 8];
    a.copy_from_slice(&hash[..8]);
    let mut b = [0u8; 8];
    b.copy_from_slice(&hash[8..]);
    let h1 = u64::from_be_bytes(a);
    let h2 = u64::from_be_bytes(b) | 1;
    (0..u64::from(k)).map(move |i| h1.wrapping_add(i.wrapping_mul(h2)) % u64::from(m))
}

fn get(bits: &[u8], i: u64) -> bool {
    let byte = (i / 8) as usize;
    bits.get(byte).is_some_and(|b| b & (1 << (i % 8)) != 0)
}

impl Bloom {
    /// Filter with explicit parameters. `m` is clamped to at least 1 and `k`
    /// to 1..=32.
    pub fn with_params(m: u32, k: u8) -> Self {
        let m = m.max(1);
        let k = k.clamp(1, MAX_K);
        Self { bits: vec![0; (m as usize).div_ceil(8)], m, k }
    }

    /// Filter sized for `expected_terms` at false-positive rate `fpr` (for
    /// example `0.01`), using `m = -n ln p / (ln 2)^2` rounded up to a whole
    /// number of bytes (at least 64 bits) and `k = round(m / n * ln 2)`
    /// clamped to 1..=32. `fpr` is clamped to `[1e-9, 0.5]`; zero terms is
    /// treated as one. This only runs on the PC that builds the filter; the
    /// reader takes `m` and `k` from the header.
    pub fn with_capacity(expected_terms: usize, fpr: f64) -> Self {
        let n = expected_terms.max(1) as f64;
        let p = if fpr.is_nan() { 0.01 } else { fpr.clamp(1e-9, 0.5) };
        let ln2 = core::f64::consts::LN_2;
        let m_f = (n * -p.ln() / (ln2 * ln2)).ceil().max(64.0);
        let m_f = (m_f / 8.0).ceil() * 8.0;
        let m = if m_f >= f64::from(u32::MAX) { u32::MAX - 7 } else { m_f as u32 };
        let k = ((f64::from(m) / n) * ln2).round().clamp(1.0, f64::from(MAX_K)) as u8;
        Self::with_params(m, k)
    }

    /// Number of bits.
    pub fn bit_count(&self) -> u32 {
        self.m
    }

    /// Number of hash probes per term.
    pub fn hash_count(&self) -> u8 {
        self.k
    }

    /// Insert a term by its keyed hash ([`keyed_hash`] of `key` and `term`).
    pub fn insert(&mut self, key: &[u8], term: &str) {
        self.insert_hash(&keyed_hash(key, term));
    }

    /// Insert an already computed 16-byte keyed hash.
    pub fn insert_hash(&mut self, hash: &[u8; 16]) {
        for i in probes(hash, self.m, self.k) {
            if let Some(b) = self.bits.get_mut((i / 8) as usize) {
                *b |= 1 << (i % 8);
            }
        }
    }

    /// Membership by keyed hash. No false negatives.
    pub fn contains(&self, key: &[u8], term: &str) -> bool {
        self.contains_hash(&keyed_hash(key, term))
    }

    /// Membership by an already computed 16-byte keyed hash.
    pub fn contains_hash(&self, hash: &[u8; 16]) -> bool {
        probes(hash, self.m, self.k).all(|i| get(&self.bits, i))
    }

    /// Serialise (see the module docs for the format).
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(BLOOM_HEADER_LEN + self.bits.len());
        out.push(BLOOM_FORMAT_VERSION);
        out.push(self.k);
        out.extend_from_slice(&self.m.to_le_bytes());
        out.extend_from_slice(&self.bits);
        out
    }

    /// Parse a serialised filter, validating the header and length.
    pub fn from_bytes(data: &[u8]) -> Result<Self, BloomError> {
        let (m, k) = parse_header(data)?;
        Ok(Self { bits: data[BLOOM_HEADER_LEN..].to_vec(), m, k })
    }

    /// Membership test directly on serialised bytes, without copying them.
    pub fn contains_serialized(data: &[u8], key: &[u8], term: &str) -> Result<bool, BloomError> {
        let (m, k) = parse_header(data)?;
        let hash = keyed_hash(key, term);
        let body = &data[BLOOM_HEADER_LEN..];
        Ok(probes(&hash, m, k).all(|i| get(body, i)))
    }
}

fn parse_header(data: &[u8]) -> Result<(u32, u8), BloomError> {
    if data.len() < BLOOM_HEADER_LEN {
        return Err(BloomError::TooShort);
    }
    if data[0] != BLOOM_FORMAT_VERSION {
        return Err(BloomError::UnknownVersion(data[0]));
    }
    let k = data[1];
    if k == 0 || k > MAX_K {
        return Err(BloomError::BadHashCount(k));
    }
    let m = u32::from_le_bytes([data[2], data[3], data[4], data[5]]);
    if m == 0 {
        return Err(BloomError::BadBitCount);
    }
    if data.len() - BLOOM_HEADER_LEN != (m as usize).div_ceil(8) {
        return Err(BloomError::BadLength);
    }
    Ok((m, k))
}
