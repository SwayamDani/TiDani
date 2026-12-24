// This computer's identity as a node: its device key, and what /aligner/register answered.
// The app registers the node (it holds the person's sign-in; this agent never does): it asks
// here for the public key, calls /aligner/register, and hands the answer back.

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use ring::rand::SecureRandom;
use ring::signature::{Ed25519KeyPair, KeyPair};

use crate::{config::AppConfig, keychain::Keychain};

/// Keychain entry holding the device key: its 32-byte Ed25519 seed, base64url without
/// padding. Passed to the aligner as SWARM_DEVICE_KEY; it signs a short-lived token with it on
/// every connect (swarm_contracts/node_connect.py). Only the public half is ever sent.
const DEVICE_KEY: &str = "aligner_device_key";

/// The audience of a node's own HTTP calls (swarm_contracts.node_connect.API_AUDIENCE).
const API_AUDIENCE: &str = "swarm-node-api";
/// The header every node token carries (swarm_contracts.node_connect.TYPE).
const TOKEN_TYPE: &str = "swarm-node-connect+jwt";

/// The device key's public half, base64url without padding. Made and stored on first use; a
/// stored value that no longer parses is replaced (the server learns the new one on register).
pub fn public_key() -> Result<String, String> {
    if let Some(seed) = Keychain::get(DEVICE_KEY)? {
        if let Ok(public) = public_key_of(&seed) {
            return Ok(public);
        }
    }
    let mut seed = [0u8; 32];
    ring::rand::SystemRandom::new().fill(&mut seed).map_err(|_| "Could not generate a device key".to_string())?;
    let seed = URL_SAFE_NO_PAD.encode(seed);
    let public = public_key_of(&seed)?;
    Keychain::set(DEVICE_KEY, &seed)?;
    Ok(public)
}

/// The stored device key's seed, if there is one. Never makes one.
pub fn stored_seed() -> Option<String> {
    Keychain::get(DEVICE_KEY).ok().flatten().filter(|seed| public_key_of(seed).is_ok())
}

fn pair(seed: &str) -> Result<Ed25519KeyPair, String> {
    let seed = URL_SAFE_NO_PAD.decode(seed).map_err(|_| "Device key is not base64url".to_string())?;
    Ed25519KeyPair::from_seed_unchecked(&seed).map_err(|_| "Device key is not an Ed25519 seed".to_string())
}

fn public_key_of(seed: &str) -> Result<String, String> {
    Ok(URL_SAFE_NO_PAD.encode(pair(seed)?.public_key().as_ref()))
}

/// A token for one of this node's HTTP calls, signed with its device key: good for 60 s and
/// once (swarm_contracts/node_connect.py). It is how the node proves itself to /aligner/verify.
fn api_token(seed: &str, node_id: &str, org_id: &str) -> Result<String, String> {
    let mut jti = [0u8; 16];
    ring::rand::SystemRandom::new().fill(&mut jti).map_err(|_| "Could not make a token id".to_string())?;
    let jti: String = jti.iter().map(|b| format!("{b:02x}")).collect();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| "The clock is before 1970".to_string())?
        .as_secs();
    sign_api_token(seed, node_id, org_id, now, &jti)
}

fn sign_api_token(seed: &str, node_id: &str, org_id: &str, now: u64, jti: &str) -> Result<String, String> {
    let pair = pair(seed)?;
    let header = URL_SAFE_NO_PAD.encode(serde_json::json!({ "alg": "EdDSA", "typ": TOKEN_TYPE }).to_string());
    let claims = serde_json::json!({
        "aud": API_AUDIENCE, "sub": node_id, "org": org_id, "jti": jti, "iat": now, "exp": now + 60,
    });
    let payload = URL_SAFE_NO_PAD.encode(claims.to_string());
    let signature = pair.sign(format!("{header}.{payload}").as_bytes());
    Ok(format!("{header}.{payload}.{}", URL_SAFE_NO_PAD.encode(signature.as_ref())))
}

/// Whether the server still holds this node: `/aligner/verify`, with a token the device key
/// signed. None when it can't be asked (offline) or there is no identity to ask with.
pub async fn verify(config: &AppConfig) -> Option<bool> {
    let node_id = config.node_id.as_deref().filter(|s| !s.is_empty())?;
    let org_id = config.orchestrator_id.as_deref().filter(|s| !s.is_empty())?;
    let token = api_token(&stored_seed()?, node_id, org_id).ok()?;
    let resp = reqwest::Client::new()
        .post(format!("{}/aligner/verify", config.server_url.trim_end_matches('/')))
        .header("Authorization", format!("Bearer {token}"))
        .json(&serde_json::json!({ "orchestrator_id": org_id }))
        .timeout(std::time::Duration::from_secs(15))
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let body: serde_json::Value = resp.json().await.ok()?;
    body.get("valid").and_then(|v| v.as_bool())
}

/// What the aligner pins from a /aligner/register answer: its id, its workspace, the grant
/// issuer, and whether the server holds the device key. Without them it refuses every
/// retrieval, so a missing field is an error. `server_url` is the API the app registered with.
pub fn store_identity(body: &serde_json::Value, server_url: &str) -> Result<(), String> {
    let node_id = body["node_id"].as_str().filter(|s| !s.is_empty()).ok_or("The answer has no node_id")?.to_string();
    let issuer =
        body["grant_issuer"].as_str().filter(|s| !s.is_empty()).ok_or("The answer has no grant_issuer")?.to_string();
    let org_id = body["orchestrator_id"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or("The answer has no orchestrator_id")?
        .to_string();
    let node_name = body["node_name"].as_str().filter(|s| !s.is_empty()).map(str::to_string);
    let device_key_registered = body["device_key"].as_bool().unwrap_or(false);
    let server_url = server_url.trim_end_matches('/').to_string();
    if !(server_url.starts_with("https://")
        || server_url.starts_with("http://127.0.0.1")
        || server_url.starts_with("http://localhost"))
    {
        return Err("The API's address must be https".to_string());
    }
    AppConfig::update(|config| {
        config.node_id = Some(node_id);
        if let Some(name) = node_name {
            config.node_name = Some(name);
        }
        config.grant_issuer = Some(issuer);
        config.device_key_registered = device_key_registered;
        config.orchestrator_id = Some(org_id);
        config.server_url = server_url;
        config.role = Some("node".to_string());
        config.activated = true;
    })?;
    // What a node held before device keys: its HMAC secret, then its bearer token.
    Keychain::delete("aligner_jwt_secret").ok();
    Keychain::delete("aligner_node_token").ok();
    Ok(())
}

/// Whether this computer was ever registered as a node.
pub fn registered(config: &AppConfig) -> bool {
    config.node_id.as_deref().is_some_and(|s| !s.is_empty())
}

/// Whether the registration is current: the identity is known, and the server holds the
/// public half of the device key in this keychain.
pub fn registration_current(config: &AppConfig) -> bool {
    [&config.node_id, &config.grant_issuer, &config.orchestrator_id]
        .iter()
        .all(|v| v.as_deref().is_some_and(|s| !s.is_empty()))
        && config.device_key_registered
        && stored_seed().is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vectors() -> serde_json::Value {
        serde_json::from_str(include_str!("../../../../shared/src/swarm_contracts/data/vectors/node_connect.json"))
            .unwrap()
    }

    fn seed_of(key: &serde_json::Value) -> String {
        let hex = key["seed"].as_str().unwrap();
        let seed: Vec<u8> =
            (0..hex.len()).step_by(2).map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap()).collect();
        URL_SAFE_NO_PAD.encode(seed)
    }

    /// A token for the API audience verifies with the public half, and carries what NodeDO checks.
    #[test]
    fn an_api_token_verifies_with_the_device_public_key() {
        let vectors = vectors();
        let key = &vectors["keys"]["device"];
        let ctx = &vectors["verify"]["context"];
        let (node, org) = (ctx["node_id"].as_str().unwrap(), ctx["org_id"].as_str().unwrap());
        let token =
            sign_api_token(&seed_of(key), node, org, 1_767_225_600, "6a1f3c5e7b9d4f2a8c0e1b3d5f7a9c2e").unwrap();
        let parts: Vec<&str> = token.split('.').collect();
        let public = URL_SAFE_NO_PAD.decode(key["public"].as_str().unwrap()).unwrap();
        ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, public)
            .verify(format!("{}.{}", parts[0], parts[1]).as_bytes(), &URL_SAFE_NO_PAD.decode(parts[2]).unwrap())
            .expect("signed by the device key");
        let header: serde_json::Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[0]).unwrap()).unwrap();
        let claims: serde_json::Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[1]).unwrap()).unwrap();
        assert_eq!(header["typ"], TOKEN_TYPE);
        assert_eq!(claims["aud"], vectors["api"]["audience"]);
        assert_eq!((claims["sub"].as_str(), claims["org"].as_str()), (Some(node), Some(org)));
        assert_eq!(claims["exp"].as_u64().unwrap() - claims["iat"].as_u64().unwrap(), 60);
    }

    /// The keys the aligner and the server verify connect tokens against.
    #[test]
    fn the_public_key_matches_the_shared_vectors() {
        for (name, key) in vectors()["keys"].as_object().unwrap() {
            assert_eq!(public_key_of(&seed_of(key)).unwrap(), key["public"].as_str().unwrap(), "{name}");
        }
    }

    #[test]
    fn a_seed_that_is_not_one_is_refused() {
        assert!(public_key_of("not base64!").is_err());
        assert!(public_key_of(&URL_SAFE_NO_PAD.encode([0u8; 31])).is_err());
    }
}
