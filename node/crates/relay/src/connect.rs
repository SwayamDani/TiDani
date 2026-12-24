//! How the node proves itself: tokens signed with its device key (RFC 0001 §9.2,
//! `swarm_contracts.node_connect`).
//!
//! Every connect sends a fresh token for [`CONNECT_AUDIENCE`] as the WebSocket subprotocol;
//! every HTTP call to the server (classifications) carries a fresh one for [`API_AUDIENCE`]
//! as `Authorization: Bearer`. The server refuses a `jti` it has seen, so a token is never
//! reused. Header `{"alg":"EdDSA","typ":"swarm-node-connect+jwt"}`, claims `aud sub org jti
//! iat exp`, 60 seconds apart.

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use ring::rand::SecureRandom;
use ring::signature::Ed25519KeyPair;
use serde::Serialize;

/// The connect token's `typ`.
pub const TOKEN_TYPE: &str = "swarm-node-connect+jwt";
/// The relay socket's audience.
pub const CONNECT_AUDIENCE: &str = "swarm-relay-aligner";
/// The node's HTTP calls' audience.
pub const API_AUDIENCE: &str = "swarm-node-api";
/// A token's lifetime.
pub const LIFETIME_SECONDS: i64 = 60;

#[derive(Serialize)]
struct Header {
    alg: &'static str,
    typ: &'static str,
}

#[derive(Serialize)]
struct Claims<'a> {
    aud: &'a str,
    sub: &'a str,
    org: &'a str,
    jti: &'a str,
    iat: i64,
    exp: i64,
}

/// This node's device key and the identity it signs for.
pub struct DeviceKey {
    pair: Ed25519KeyPair,
    node_id: String,
    org_id: String,
}

impl std::fmt::Debug for DeviceKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeviceKey").field("node_id", &self.node_id).field("org_id", &self.org_id).finish()
    }
}

/// Why there is no usable device key.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DeviceKeyError {
    /// Nothing to sign with: the node must be registered again.
    #[error("no device key: this node must be registered again")]
    Missing,
    /// `SWARM_DEVICE_KEY` is not a 32-byte seed in base64url.
    #[error("SWARM_DEVICE_KEY is not a device key")]
    Malformed,
    /// The system could not produce randomness for a token id.
    #[error("no randomness for a token id")]
    Random,
}

impl DeviceKey {
    /// A key from its 32-byte seed, for `node_id` in `org_id`.
    pub fn from_seed(seed: &[u8], node_id: &str, org_id: &str) -> Result<Self, DeviceKeyError> {
        if seed.len() != 32 {
            return Err(DeviceKeyError::Malformed);
        }
        let pair = Ed25519KeyPair::from_seed_unchecked(seed).map_err(|_| DeviceKeyError::Malformed)?;
        Ok(DeviceKey { pair, node_id: node_id.to_string(), org_id: org_id.to_string() })
    }

    /// `device_key_from_environment`, with the identity it signs for: the seed in
    /// `SWARM_DEVICE_KEY` (base64url, padding optional), `SWARM_NODE_ID`, `SWARM_ORG_ID`.
    ///
    /// As in the Python client, a key without both ids is not used.
    pub fn from_environment() -> Result<Self, DeviceKeyError> {
        let raw = std::env::var("SWARM_DEVICE_KEY").map(|v| v.trim().to_string()).unwrap_or_default();
        DeviceKey::from_encoded(&raw)
    }

    /// The seed `raw` (base64url, padding optional; how the agent hands it over on stdin),
    /// with the ids from `SWARM_NODE_ID` and `SWARM_ORG_ID` (not secret).
    pub fn from_encoded(raw: &str) -> Result<Self, DeviceKeyError> {
        let get = |name: &str| std::env::var(name).map(|v| v.trim().to_string()).unwrap_or_default();
        let (raw, node_id, org_id) = (raw.trim(), get("SWARM_NODE_ID"), get("SWARM_ORG_ID"));
        if raw.is_empty() {
            return Err(DeviceKeyError::Missing);
        }
        let seed = decode_seed(raw).ok_or(DeviceKeyError::Malformed)?;
        if node_id.is_empty() || org_id.is_empty() {
            return Err(DeviceKeyError::Missing);
        }
        DeviceKey::from_seed(&seed, &node_id, &org_id)
    }

    /// The node this key signs for.
    pub fn node_id(&self) -> &str {
        &self.node_id
    }

    /// The workspace this key signs for.
    pub fn org_id(&self) -> &str {
        &self.org_id
    }

    /// A token for `audience`, issued at `now`, with id `jti`.
    pub fn sign(&self, audience: &str, now: i64, jti: &str) -> String {
        let header = serde_json::to_vec(&Header { alg: "EdDSA", typ: TOKEN_TYPE }).unwrap_or_default();
        let claims =
            Claims { aud: audience, sub: &self.node_id, org: &self.org_id, jti, iat: now, exp: now + LIFETIME_SECONDS };
        let claims = serde_json::to_vec(&claims).unwrap_or_default();
        let input = format!("{}.{}", URL_SAFE_NO_PAD.encode(header), URL_SAFE_NO_PAD.encode(claims));
        let signature = self.pair.sign(input.as_bytes());
        format!("{input}.{}", URL_SAFE_NO_PAD.encode(signature.as_ref()))
    }

    /// A fresh token for `audience`, valid from now for 60 s, with a random 128-bit id.
    pub fn fresh(&self, audience: &str, now_unix: f64) -> Result<String, DeviceKeyError> {
        let mut jti = [0u8; 16];
        ring::rand::SystemRandom::new().fill(&mut jti).map_err(|_| DeviceKeyError::Random)?;
        let jti: String = jti.iter().map(|b| format!("{b:02x}")).collect();
        Ok(self.sign(audience, now_unix as i64, &jti))
    }
}

fn decode_seed(raw: &str) -> Option<Vec<u8>> {
    use base64::alphabet::URL_SAFE;
    use base64::engine::general_purpose::{GeneralPurpose, GeneralPurposeConfig};
    use base64::engine::DecodePaddingMode;
    const LENIENT: GeneralPurpose = GeneralPurpose::new(
        &URL_SAFE,
        GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent),
    );
    LENIENT.decode(raw).ok().filter(|s| s.len() == 32)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use crate::testing::shared_json;

    fn seed(hex: &str) -> Vec<u8> {
        (0..32).map(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap()).collect()
    }

    fn device() -> (DeviceKey, serde_json::Value) {
        let v = shared_json("vectors/node_connect.json");
        let ctx = &v["verify"]["context"];
        let key = DeviceKey::from_seed(
            &seed(v["keys"]["device"]["seed"].as_str().unwrap()),
            ctx["node_id"].as_str().unwrap(),
            ctx["org_id"].as_str().unwrap(),
        )
        .unwrap();
        (key, v)
    }

    fn claims_of(token: &str) -> serde_json::Value {
        let payload = token.split('.').nth(1).unwrap();
        serde_json::from_slice(&URL_SAFE_NO_PAD.decode(payload).unwrap()).unwrap()
    }

    #[test]
    fn a_connect_token_is_byte_for_byte_the_shared_one() {
        let (key, v) = device();
        let case = &v["verify"]["cases"][0];
        assert_eq!(case["outcome"], "ok");
        let claims = &case["claims"];
        let token = key.sign(CONNECT_AUDIENCE, claims["iat"].as_i64().unwrap(), claims["jti"].as_str().unwrap());
        assert_eq!(token, case["token"].as_str().unwrap());
    }

    #[test]
    fn an_api_token_is_byte_for_byte_the_shared_one() {
        let (key, v) = device();
        let case = &v["api"]["cases"][0];
        let expected = case["token"].as_str().unwrap();
        let claims = claims_of(expected);
        let token = key.sign(API_AUDIENCE, claims["iat"].as_i64().unwrap(), claims["jti"].as_str().unwrap());
        assert_eq!(token, expected);
    }

    #[test]
    fn each_fresh_token_has_its_own_id_and_a_sixty_second_life() {
        let (key, _) = device();
        let (a, b) = (
            key.fresh(CONNECT_AUDIENCE, 1_767_225_600.7).unwrap(),
            key.fresh(CONNECT_AUDIENCE, 1_767_225_600.7).unwrap(),
        );
        assert_ne!(a, b);
        let claims = claims_of(&a);
        assert_eq!(claims["exp"].as_i64().unwrap() - claims["iat"].as_i64().unwrap(), 60);
        assert_eq!(claims["iat"], 1_767_225_600);
        assert_eq!(claims["jti"].as_str().unwrap().len(), 32);
        assert_eq!(claims["aud"], CONNECT_AUDIENCE);
    }

    #[test]
    fn a_seed_decodes_padded_or_not_and_must_be_32_bytes() {
        let seed: Vec<u8> = (0..32).collect();
        let text = URL_SAFE_NO_PAD.encode(&seed);
        assert_eq!(decode_seed(&text).unwrap(), seed);
        assert_eq!(decode_seed(&format!("{text}=")).unwrap(), seed);
        assert!(decode_seed("not-a-key").is_none());
        assert!(decode_seed(&URL_SAFE_NO_PAD.encode([0u8; 31])).is_none());
    }
}
