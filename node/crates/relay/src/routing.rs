//! The routing wire contract: the `routing_key` frame (server → node) and `node_profile`
//! version 3 (node → server), which adds Bloom filters of identifier-like terms and file
//! names to a band's centroids. Pinned by `vectors/routing.json`.
//!
//! A node sends v3 only on a connection where it has received a valid `routing_key`;
//! otherwise it sends the v2 profile of [`crate::frames`]. The Bloom filters are keyed with
//! the routing key (`swarm_tokenizer::filter_key`), so the key never appears in a frame the
//! node sends and must not appear in a log: [`RoutingKey`] and [`RoutingConfig`] redact it
//! in `Debug`.

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;

use crate::clearance::Clearance;
use crate::frames::{
    ascending, chars, de_whole, invalid, Checked, FrameError, NodeProfile, NodeProfileType, Tag, TagName, V2,
};

/// Most bits in a band's term filter (32 KiB).
pub const MAX_TERM_FILTER_BITS: u32 = 262_144;
/// Most bits in a band's file-name filter (8 KiB).
pub const MAX_NAME_FILTER_BITS: u32 = 65_536;
/// Fewest bits in any filter.
pub const MIN_FILTER_BITS: u32 = 64;
/// Most hashes in any filter.
pub const MAX_FILTER_HASHES: u32 = 32;
/// Most centroids in a v3 band.
pub const MAX_PROFILE_V3_CENTROIDS: usize = 16;
/// Fewest chunks a v3 centroid averages.
pub const MIN_CLUSTER_CHUNKS: i64 = 20;
/// Bands in a profile.
pub const MAX_PROFILE_BANDS: usize = 8;
/// Length of the routing key in bytes.
pub const ROUTING_KEY_BYTES: usize = 32;
/// The newest profile version this crate can send.
pub const PROFILE_VERSION: i64 = 3;

/// The `routing_key` frame type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoutingKeyType {}
impl TagName for RoutingKeyType {
    const NAME: &'static str = "routing_key";
}

/// The `v` field of `node_profile` v3: always 3.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct V3;

impl Default for V3 {
    fn default() -> Self {
        V3
    }
}

impl Serialize for V3 {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_u8(3)
    }
}

impl<'de> Deserialize<'de> for V3 {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        match Value::deserialize(deserializer)? {
            Value::Number(n) if n.as_u64() == Some(3) => Ok(V3),
            _ => Err(D::Error::custom("unsupported profile version")),
        }
    }
}

fn is_key_id(text: &str) -> bool {
    (1..=64).contains(&text.len()) && text.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

// ---------------------------------------------------------------------------------------
// routing_key
// ---------------------------------------------------------------------------------------

/// Server → node: the key the routing filters are keyed with, and the newest profile
/// version the cloud reads.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoutingKey {
    /// Always 2.
    #[serde(default)]
    pub v: V2,
    /// `routing_key`.
    #[serde(rename = "type", default)]
    pub kind: Tag<RoutingKeyType>,
    /// Names the key; 1 to 64 of `A-Za-z0-9_-`.
    pub key_id: String,
    /// 32 bytes, base64url without padding.
    pub key: String,
    /// The newest `node_profile` version the cloud reads; at least 3.
    #[serde(deserialize_with = "de_whole")]
    pub profile_version: i64,
}

impl std::fmt::Debug for RoutingKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RoutingKey")
            .field("key_id", &self.key_id)
            .field("key", &"<redacted>")
            .field("profile_version", &self.profile_version)
            .finish()
    }
}

impl RoutingKey {
    /// The contract's rules.
    pub fn check(&self) -> Result<(), FrameError> {
        if !is_key_id(&self.key_id) {
            return Err(invalid("key_id"));
        }
        if self.key.len() != 43 || decode_key(&self.key).is_none() {
            return Err(invalid("key"));
        }
        if self.profile_version < PROFILE_VERSION {
            return Err(invalid("profile_version"));
        }
        Ok(())
    }

    /// The key's 32 bytes. Zeros if the frame does not [`check`](Self::check).
    pub fn key_bytes(&self) -> [u8; 32] {
        decode_key(&self.key).unwrap_or([0; 32])
    }

    /// What the profile loop needs from this frame.
    pub fn config(&self) -> RoutingConfig {
        RoutingConfig { key_id: self.key_id.clone(), key: self.key_bytes(), profile_version: self.profile_version }
    }
}

fn decode_key(text: &str) -> Option<[u8; 32]> {
    let bytes = URL_SAFE_NO_PAD.decode(text).ok()?;
    <[u8; 32]>::try_from(bytes.as_slice()).ok()
}

impl Checked for RoutingKey {
    fn validate(&self) -> Result<(), FrameError> {
        self.check()
    }
}

/// A routing key as the profile source uses it. Not `Serialize`; `Debug` redacts the key.
#[derive(Clone, PartialEq, Eq)]
pub struct RoutingConfig {
    /// Names the key; goes into every filter built with it.
    pub key_id: String,
    /// The key.
    pub key: [u8; 32],
    /// The newest profile version the cloud reads.
    pub profile_version: i64,
}

impl std::fmt::Debug for RoutingConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RoutingConfig")
            .field("key_id", &self.key_id)
            .field("key", &"<redacted>")
            .field("profile_version", &self.profile_version)
            .finish()
    }
}

// ---------------------------------------------------------------------------------------
// node_profile v3
// ---------------------------------------------------------------------------------------

/// One Bloom filter, in the tokenizer crate's wire format.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BloomFilterFrame {
    /// The routing key that built it.
    pub key_id: String,
    /// The tokenizer's version; at least 1.
    #[serde(deserialize_with = "de_whole")]
    pub tokenizer_version: i64,
    /// Bits.
    #[serde(deserialize_with = "de_whole")]
    pub m: i64,
    /// Hashes.
    #[serde(deserialize_with = "de_whole")]
    pub k: i64,
    /// The filter's bytes, base64url without padding.
    pub bits: String,
}

impl BloomFilterFrame {
    /// A filter frame for `bloom`.
    pub fn from_bloom(bloom: &swarm_tokenizer::Bloom, key_id: &str, tokenizer_version: u32) -> Self {
        BloomFilterFrame {
            key_id: key_id.to_string(),
            tokenizer_version: i64::from(tokenizer_version),
            m: i64::from(bloom.bit_count()),
            k: i64::from(bloom.hash_count()),
            bits: URL_SAFE_NO_PAD.encode(bloom.to_bytes()),
        }
    }

    /// The contract's rules, with `max_bits` the cap for this filter's kind
    /// ([`MAX_TERM_FILTER_BITS`] or [`MAX_NAME_FILTER_BITS`]).
    pub fn check(&self, max_bits: u32) -> Result<(), FrameError> {
        if !is_key_id(&self.key_id) {
            return Err(invalid("filter key_id"));
        }
        if self.tokenizer_version < 1 {
            return Err(invalid("tokenizer_version"));
        }
        if !(i64::from(MIN_FILTER_BITS)..=i64::from(max_bits)).contains(&self.m) {
            return Err(invalid("filter bits out of range"));
        }
        if !(1..=i64::from(MAX_FILTER_HASHES)).contains(&self.k) {
            return Err(invalid("filter hashes out of range"));
        }
        let Ok(bytes) = URL_SAFE_NO_PAD.decode(&self.bits) else {
            return Err(invalid("filter bits are not base64url"));
        };
        let (m, k) = (self.m as usize, self.k as u8);
        if bytes.len() != swarm_tokenizer::BLOOM_HEADER_LEN + m.div_ceil(8) {
            return Err(invalid("filter length"));
        }
        let header_m = u32::from_le_bytes([bytes[2], bytes[3], bytes[4], bytes[5]]) as usize;
        if bytes[0] != swarm_tokenizer::BLOOM_FORMAT_VERSION || bytes[1] != k || header_m != m {
            return Err(invalid("filter header"));
        }
        swarm_tokenizer::Bloom::from_bytes(&bytes).map_err(|e| invalid(format!("filter: {e:?}")))?;
        Ok(())
    }
}

/// One centroid of a v3 band: the int8 vector and how many chunks it averages.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CentroidV3 {
    /// int8 in base64url without padding.
    pub c: String,
    /// Chunks averaged; at least [`MIN_CLUSTER_CHUNKS`].
    #[serde(deserialize_with = "de_whole")]
    pub n: i64,
}

/// What a node says about the chunks whose level is between `lo` and `hi`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfileBandV3 {
    /// The band's lowest level.
    pub lo: Clearance,
    /// The band's highest level.
    pub hi: Clearance,
    /// At most [`MAX_PROFILE_V3_CENTROIDS`].
    pub centroids: Vec<CentroidV3>,
    /// Identifier-like terms of the band's chunks.
    #[serde(default)]
    pub terms: Option<BloomFilterFrame>,
    /// Names of the files whose lowest chunk is in the band.
    #[serde(default)]
    pub names: Option<BloomFilterFrame>,
}

/// Node → server: what a node's chunks are about, per band, version 3.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NodeProfileV3 {
    /// Always 3.
    #[serde(default)]
    pub v: V3,
    /// `node_profile`.
    #[serde(rename = "type", default)]
    pub kind: Tag<NodeProfileType>,
    /// The embedding model, 1 to 200 characters.
    pub model: String,
    /// The embedding dimension, 1 to 1024.
    #[serde(deserialize_with = "de_whole")]
    pub dimension: i64,
    /// At most 8, ascending without overlap; none means nothing to say.
    pub bands: Vec<ProfileBandV3>,
}

impl NodeProfileV3 {
    /// A profile with these bands.
    pub fn new(model: String, dimension: i64, bands: Vec<ProfileBandV3>) -> Self {
        NodeProfileV3 { v: V3, kind: Tag::default(), model, dimension, bands }
    }

    /// The contract's limits and ordering.
    pub fn check(&self) -> Result<(), FrameError> {
        if !(1..=200).contains(&chars(&self.model)) {
            return Err(invalid("model length"));
        }
        if !(1..=crate::frames::MAX_PROFILE_DIMENSION).contains(&self.dimension) {
            return Err(invalid("dimension"));
        }
        if self.bands.len() > MAX_PROFILE_BANDS {
            return Err(invalid("too many bands"));
        }
        let expected = (self.dimension as usize * 4).div_ceil(3);
        for band in &self.bands {
            if band.centroids.is_empty() && band.terms.is_none() && band.names.is_none() {
                return Err(invalid("an empty band"));
            }
            if band.centroids.len() > MAX_PROFILE_V3_CENTROIDS {
                return Err(invalid("centroid count"));
            }
            for c in &band.centroids {
                let base64url = c.c.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
                if !base64url || c.c.len() != expected {
                    return Err(invalid("centroid"));
                }
                if c.n < MIN_CLUSTER_CHUNKS {
                    return Err(invalid("centroid n"));
                }
            }
            if let Some(f) = &band.terms {
                f.check(MAX_TERM_FILTER_BITS)?;
            }
            if let Some(f) = &band.names {
                f.check(MAX_NAME_FILTER_BITS)?;
            }
        }
        ascending(self.bands.iter().map(|b| (b.lo, b.hi)))
    }
}

impl Checked for NodeProfileV3 {
    fn validate(&self) -> Result<(), FrameError> {
        self.check()
    }
}

/// A `node_profile` in either version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProfileFrame {
    /// Version 2: centroids only.
    V2(NodeProfile),
    /// Version 3: centroids with counts, and Bloom filters.
    V3(NodeProfileV3),
}

impl ProfileFrame {
    /// The empty ("nothing to say") profile of `version`: v3 for 3 and above, else v2.
    pub fn empty(version: i64, model: String, dimension: i64) -> Self {
        if version >= PROFILE_VERSION {
            ProfileFrame::V3(NodeProfileV3::new(model, dimension, Vec::new()))
        } else {
            ProfileFrame::V2(NodeProfile::new(model, dimension, Vec::new()))
        }
    }

    /// The contract's limits for its version.
    pub fn check(&self) -> Result<(), FrameError> {
        match self {
            ProfileFrame::V2(p) => p.check(),
            ProfileFrame::V3(p) => p.check(),
        }
    }

    /// The frame as JSON text.
    pub fn to_json(&self) -> Result<String, String> {
        match self {
            ProfileFrame::V2(p) => serde_json::to_string(p),
            ProfileFrame::V3(p) => serde_json::to_string(p),
        }
        .map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests;
