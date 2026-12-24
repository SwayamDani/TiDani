//! Test helpers: the shared contract's JSON files, read from the repository.

#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use ring::signature::{Ed25519KeyPair, KeyPair};
use serde_json::{json, Value};

use crate::clock::Clock;

/// `shared/src/swarm_contracts/data/<path>`, parsed.
pub(crate) fn shared_json(path: &str) -> serde_json::Value {
    let file = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../shared/src/swarm_contracts/data").join(path);
    let text = std::fs::read_to_string(&file).expect("the shared contract data is in the repository");
    serde_json::from_str(&text).expect("shared contract data is JSON")
}

// Signing as the server does, and a clock tests can move.

pub(crate) struct TestClock {
    pub mono: Mutex<f64>,
    pub unix_offset: Mutex<f64>,
}

impl TestClock {
    pub fn new() -> Arc<Self> {
        Arc::new(TestClock { mono: Mutex::new(1000.0), unix_offset: Mutex::new(0.0) })
    }
    pub fn advance(&self, seconds: f64) {
        *self.mono.lock().unwrap() += seconds;
    }
}

impl Clock for TestClock {
    fn unix(&self) -> f64 {
        crate::clock::SystemClock::shared().unix() + *self.unix_offset.lock().unwrap()
    }
    fn monotonic(&self) -> f64 {
        *self.mono.lock().unwrap()
    }
}

pub(crate) fn now() -> i64 {
    crate::clock::SystemClock::shared().unix() as i64
}

pub(crate) fn pair(seed: [u8; 32]) -> Ed25519KeyPair {
    Ed25519KeyPair::from_seed_unchecked(&seed).unwrap()
}

/// A compact JWS over `header` and `claims`, signed with `key`.
pub(crate) fn sign(header: &Value, claims: &Value, key: &Ed25519KeyPair) -> String {
    let h = URL_SAFE_NO_PAD.encode(serde_json::to_vec(header).unwrap());
    let p = URL_SAFE_NO_PAD.encode(serde_json::to_vec(claims).unwrap());
    let sig = key.sign(format!("{h}.{p}").as_bytes());
    format!("{h}.{p}.{}", URL_SAFE_NO_PAD.encode(sig.as_ref()))
}

pub(crate) fn jwk(kid: &str, key: &Ed25519KeyPair) -> Value {
    json!({"kty": "OKP", "crv": "Ed25519", "x": URL_SAFE_NO_PAD.encode(key.public_key().as_ref()),
           "kid": kid, "alg": "EdDSA", "use": "sig"})
}

/// A fixed key set: one key, `kid` "t1", seed `[7; 32]`.
pub(crate) struct StaticKeys;

impl crate::grants::KeySetSource for StaticKeys {
    fn platform(&self) -> crate::grants::BoxFuture<'_, Result<Value, String>> {
        Box::pin(async { Ok(json!({ "keys": [jwk("t1", &pair([7; 32]))] })) })
    }
    fn workspace(&self) -> Option<crate::grants::BoxFuture<'_, Result<Option<Value>, String>>> {
        None
    }
}

pub(crate) const T_ORG: &str = "0b9f5a2e-6c1d-4a8e-9f3b-2d7c4e1a5b60";
pub(crate) const T_NODE: &str = "c3d4e5f6-a7b8-4c9d-8e0f-1a2b3c4d5e6f";
pub(crate) const T_ISSUER: &str = "test-issuer";

pub(crate) fn t_identity() -> crate::grants::NodeIdentity {
    crate::grants::NodeIdentity { org_id: T_ORG.into(), node_id: T_NODE.into(), issuer: T_ISSUER.into() }
}

/// A verifier for [`t_identity`] over [`StaticKeys`], configured with floor `B` when `configured`.
pub(crate) fn t_verifier(configured: bool) -> Arc<crate::grants::GrantVerifier> {
    let v = crate::grants::GrantVerifier::new(t_identity(), Arc::new(StaticKeys), TestClock::new());
    if configured {
        v.configure(&t_config("B"));
    }
    Arc::new(v)
}

pub(crate) fn t_config(floor: &str) -> crate::frames::NodeConfig {
    crate::frames::from_value(
        json!({"type": "node_config", "org_id": T_ORG, "node_id": T_NODE, "floor": floor, "issuer": T_ISSUER}),
    )
    .unwrap()
}

/// A grant for [`t_identity`] at `level`, signed by [`StaticKeys`].
pub(crate) fn t_grant(level: &str) -> String {
    let n = now();
    let claims = json!({"iss": T_ISSUER, "aud": T_NODE, "org": T_ORG, "sub": "1f2e3d4c-5b6a-4978-8695-a4b3c2d1e0f9",
                        "lvl": level, "sid": "5e2c8b1a-3f4d-4e6a-8b9c-7d1e2f3a4b5c", "jti": format!("jti-{level}"),
                        "iat": n, "nbf": n, "exp": n + 300});
    sign(&json!({"alg": "EdDSA", "kid": "t1"}), &claims, &pair([7; 32]))
}

/// A retrieve frame as JSON.
pub(crate) fn t_retrieve(request_id: &str, grant: &str, payload: Value) -> Value {
    json!({"type": "retrieve", "v": 2, "request_id": request_id, "grant": grant, "payload": payload})
}
