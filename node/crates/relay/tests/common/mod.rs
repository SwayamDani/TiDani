//! Shared by the integration tests: an issuer that signs as the cloud does, a fake handler,
//! and a client wired from the crate's public parts.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used, clippy::panic, missing_docs)]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use relay::client::{RelayClient, RelayParts, Timing};
use relay::clock::SystemClock;
use relay::connect::DeviceKey;
use relay::egress::{EgressControls, ProfileRequest, ProfileSource};
use relay::frames::{NodeProfile, NodeStats, RetrieveRequest, RetrievedChunk};
use relay::grants::{BoxFuture, GrantVerifier, KeySetSource, NodeIdentity};
use relay::logs::LogBuffer;
use relay::retrieval::{
    AccessLog, AccessRecord, Responder, RetrievalContext, RetrievalFailure, RetrievalHandler, RetrievalOutput,
    RetrievalPool,
};
use relay::routing::{BloomFilterFrame, CentroidV3, NodeProfileV3, ProfileBandV3, ProfileFrame};
use ring::signature::{Ed25519KeyPair, KeyPair};
use serde_json::{json, Value};

pub const ORG: &str = "0b9f5a2e-6c1d-4a8e-9f3b-2d7c4e1a5b60";
pub const NODE: &str = "c3d4e5f6-a7b8-4c9d-8e0f-1a2b3c4d5e6f";
pub const ISSUER: &str = "https://cloud.test.invalid";
pub const DEVICE_SEED: [u8; 32] = [5; 32];
pub const GRANT_SEED: [u8; 32] = [7; 32];

pub fn pair(seed: [u8; 32]) -> Ed25519KeyPair {
    Ed25519KeyPair::from_seed_unchecked(&seed).unwrap()
}

pub fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64
}

pub fn grant(level: &str) -> String {
    let h = URL_SAFE_NO_PAD.encode(br#"{"alg":"EdDSA","kid":"g1","typ":"JWT"}"#);
    let n = now();
    let claims = json!({"iss": ISSUER, "aud": NODE, "org": ORG, "sub": "1f2e3d4c-5b6a-4978-8695-a4b3c2d1e0f9",
                        "lvl": level, "sid": "5e2c8b1a-3f4d-4e6a-8b9c-7d1e2f3a4b5c", "jti": "grant-1",
                        "iat": n, "nbf": n, "exp": n + 300});
    let p = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&claims).unwrap());
    let sig = pair(GRANT_SEED).sign(format!("{h}.{p}").as_bytes());
    format!("{h}.{p}.{}", URL_SAFE_NO_PAD.encode(sig.as_ref()))
}

pub fn retrieve_frame(request_id: &str, level: &str, query: &str) -> String {
    json!({"type": "retrieve", "v": 2, "request_id": request_id, "grant": grant(level), "payload": {"query": query}})
        .to_string()
}

pub fn node_config(floor: &str) -> String {
    json!({"type": "node_config", "v": 2, "org_id": ORG, "node_id": NODE, "floor": floor, "issuer": ISSUER}).to_string()
}

/// The claims of a connect token, unverified, after checking its signature by the device key.
pub fn verified_connect_claims(token: &str) -> Value {
    let parts: Vec<&str> = token.split('.').collect();
    assert_eq!(parts.len(), 3);
    let public = pair(DEVICE_SEED).public_key().as_ref().to_vec();
    ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, public)
        .verify(format!("{}.{}", parts[0], parts[1]).as_bytes(), &URL_SAFE_NO_PAD.decode(parts[2]).unwrap())
        .expect("signed by the device key");
    serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[1]).unwrap()).unwrap()
}

pub struct Keys;

impl KeySetSource for Keys {
    fn platform(&self) -> BoxFuture<'_, Result<Value, String>> {
        let x = URL_SAFE_NO_PAD.encode(pair(GRANT_SEED).public_key().as_ref());
        Box::pin(
            async move { Ok(json!({"keys": [{"kty": "OKP", "crv": "Ed25519", "x": x, "kid": "g1", "alg": "EdDSA"}]})) },
        )
    }
    fn workspace(&self) -> Option<BoxFuture<'_, Result<Option<Value>, String>>> {
        None
    }
}

/// Answers with one chunk at level A, after `delay`; records the cancel tokens it saw.
#[derive(Default)]
pub struct Handler {
    pub delay: Mutex<Duration>,
    pub calls: AtomicUsize,
    pub cancelled_seen: AtomicUsize,
}

impl RetrievalHandler for Handler {
    fn retrieve(&self, request: &RetrieveRequest, ctx: &RetrievalContext) -> Result<RetrievalOutput, RetrievalFailure> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let delay = *self.delay.lock().unwrap();
        let started = std::time::Instant::now();
        while started.elapsed() < delay {
            if ctx.cancel.is_cancelled() {
                self.cancelled_seen.fetch_add(1, Ordering::SeqCst);
                return Err(RetrievalFailure("cancelled".into()));
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let chunk: RetrievedChunk = serde_json::from_value(json!({
            "text": format!("answer to {}", request.query), "score": 0.9, "source": "notes/a.md",
            "chunk_id": "c1", "level": "A", "vertical": "text"
        }))
        .unwrap();
        Ok(RetrievalOutput { results: vec![chunk], source_names: vec![], match_state: None })
    }
}

#[derive(Default)]
pub struct Access(pub Mutex<Vec<AccessRecord>>);

impl AccessLog for Access {
    fn record(&self, record: &AccessRecord) {
        self.0.lock().unwrap().push(record.clone());
    }
}

/// One band of stats; a profile of dimension 4. Records every request, and answers v3 (with
/// a terms filter when `bloom`) when the connection has a routing key.
#[derive(Default)]
pub struct Profile {
    pub requests: Mutex<Vec<ProfileRequest>>,
}

impl ProfileSource for Profile {
    fn stats(&self) -> Result<NodeStats, String> {
        serde_json::from_value(json!({"type": "node_stats", "bands": [{"lo": "A", "hi": "B", "files": {".md": 3}}]}))
            .map_err(|e| e.to_string())
    }
    fn profile(&self, req: &ProfileRequest) -> Result<Option<ProfileFrame>, String> {
        self.requests.lock().unwrap().push(req.clone());
        let Some(routing) = &req.routing else {
            let p = json!({"type": "node_profile", "model": "test-model", "dimension": 4,
                           "bands": [{"lo": "A", "hi": "B", "centroids": ["AAAAAA"]}]});
            return serde_json::from_value::<NodeProfile>(p)
                .map(|p| Some(ProfileFrame::V2(p)))
                .map_err(|e| e.to_string());
        };
        let terms = req.bloom.then(|| {
            let mut bloom = swarm_tokenizer::Bloom::with_params(128, 3);
            let key = swarm_tokenizer::filter_key(&routing.key, swarm_tokenizer::FilterKind::Terms, "A", "B");
            bloom.insert_hash(&swarm_tokenizer::keyed_hash(&key, "inv-1"));
            BloomFilterFrame::from_bloom(&bloom, &routing.key_id, 2)
        });
        let band = ProfileBandV3 {
            lo: relay::clearance::Clearance::parse("A").unwrap(),
            hi: relay::clearance::Clearance::parse("B").unwrap(),
            centroids: vec![CentroidV3 { c: "AAAAAA".into(), n: 20 }],
            terms,
            names: None,
        };
        Ok(Some(ProfileFrame::V3(NodeProfileV3::new("test-model".into(), 4, vec![band]))))
    }
    fn profile_model(&self) -> Option<(String, i64)> {
        Some(("test-model".into(), 4))
    }
}

pub struct Wired {
    pub client: Arc<RelayClient>,
    pub handler: Arc<Handler>,
    pub access: Arc<Access>,
    pub controls: EgressControls,
    pub logs: Arc<LogBuffer>,
    pub source: Arc<Profile>,
}

pub fn fast_timing() -> Timing {
    Timing {
        ws_ping_interval: Duration::from_secs(30),
        ws_ping_timeout: Duration::from_secs(30),
        presence_ping: Duration::from_millis(200),
        close_timeout: Duration::from_millis(500),
        frames_interval: Duration::from_millis(200),
        log_poll: Duration::from_millis(50),
        initial_backoff: 0.05,
        max_backoff: 0.1,
        healthy_after: Duration::from_secs(30),
        outbound_queue: 16,
    }
}

pub fn wire(server_url: &str, pool: RetrievalPool, timing: Timing, with_profile: bool) -> Wired {
    let clock = SystemClock::shared();
    let identity = NodeIdentity { org_id: ORG.into(), node_id: NODE.into(), issuer: ISSUER.into() };
    let verifier = Arc::new(GrantVerifier::new(identity, Arc::new(Keys), clock.clone()));
    let handler = Arc::new(Handler::default());
    let access = Arc::new(Access::default());
    let responder = Arc::new(Responder::new(Some(verifier), pool, handler.clone(), access.clone(), clock.clone()));
    let controls = EgressControls::default();
    let logs = Arc::new(LogBuffer::default());
    let source = Arc::new(Profile::default());
    let profile: Option<Arc<dyn ProfileSource>> = if with_profile { Some(source.clone()) } else { None };
    let client = RelayClient::new(RelayParts {
        server_url: server_url.to_string(),
        node_name: "test-node".into(),
        device_key: Some(Arc::new(DeviceKey::from_seed(&DEVICE_SEED, NODE, ORG).unwrap())),
        responder,
        sync: None,
        profile,
        controls: controls.clone(),
        logs: logs.clone(),
        clock,
        timing,
    });
    Wired { client, handler, access, controls, logs, source }
}
