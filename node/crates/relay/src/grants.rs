//! Grants: the server's Ed25519-signed statement that one person may read this node at one
//! level, for one session. Ported from `swarm_contracts.grants.verify_grant` (with PyJWT's
//! checks spelled out) and `aligner/src/relay/grants.py`'s `GrantVerifier`.
//!
//! A grant is checked, in this order, and refused at the first failure:
//!
//! 1. three dot-separated base64url segments; a header that is a JSON object, has no
//!    `crit` and no `b64: false`, and whose `kid`, if present, is a string;
//! 2. `alg` is exactly `EdDSA` (so `none`, `HS256` keyed with the public key and RFC 9864's
//!    `Ed25519` are refused);
//! 3. `kid` is a non-empty string naming a key in the key set; an unknown one is
//!    [`GrantError::UnknownKey`], which makes the verifier re-fetch the set (at most once
//!    every [`UNKNOWN_KID_REFRESH_SECONDS`]) and try once more;
//! 4. the Ed25519 signature over `header.payload`;
//! 5. the payload is a JSON object holding `iss`, `aud`, `exp`, `nbf`, `iat`, `sub`, none null;
//! 6. `nbf` is not after now + [`LEEWAY_SECONDS`]; `exp` is after now − [`LEEWAY_SECONDS`];
//! 7. `iss` is a string equal to the configured issuer;
//! 8. `aud` is a string, or a list of strings, holding this node's id exactly as configured;
//! 9. `sub` and `jti` are strings;
//! 10. the claims are exactly `iss aud org sub lvl sid jti iat nbf exp` (no other claim):
//!     `aud`, `org`, `sub`, `sid` UUIDs, `lvl` a clearance, the times integers — so `aud`
//!     as a list fails here;
//! 11. `org` (canonicalised) equals this node's workspace;
//! 12. `lvl` is at or above this node's floor, which arrives in `node_config`; until it
//!     has, every grant is refused with [`GrantError::NotConfigured`].
//!
//! Key fetches that fail are not repeated per request: after a failure the verifier waits a
//! jittered, exponentially growing time ([`KEYSET_RETRY_INITIAL_SECONDS`] up to
//! [`KEYSET_RETRY_MAX_SECONDS`]) before it tries again, and refuses (fail closed) whatever
//! needs a fetch meanwhile. A success resets it. (The Python client re-tried on every grant.)
//!
//! There is no replay check: a grant is issued once per (session, node) and is meant to be
//! presented with every retrieval of that session. Its `jti` is recorded in the access log.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use base64::alphabet::URL_SAFE;
use base64::engine::general_purpose::{GeneralPurpose, GeneralPurposeConfig};
use base64::engine::DecodePaddingMode;
use base64::Engine;
use serde::Serialize;
use serde_json::{Map, Value};

use crate::clearance::Clearance;
use crate::clock::Clock;
use crate::frames::{whole_number, FrameError, NodeConfig};
use crate::ids::canonical_uuid;

/// The only accepted algorithm.
pub const ALGORITHM: &str = "EdDSA";
/// Clock skew tolerated on `nbf` and `exp`.
pub const LEEWAY_SECONDS: f64 = 10.0;
/// The platform key set's path; the workspace's own set is at `{JWKS_PATH}/{org_id}`.
pub const JWKS_PATH: &str = "/.well-known/swarm-grant-keys";
/// Keys are re-fetched at least this often (the server's Cache-Control).
pub const JWKS_MAX_AGE_SECONDS: f64 = 300.0;
/// An unknown `kid` triggers a re-fetch at most this often.
pub const UNKNOWN_KID_REFRESH_SECONDS: f64 = 30.0;

/// After a failed key fetch the first wait is up to this long (seconds)...
pub const KEYSET_RETRY_INITIAL_SECONDS: f64 = 1.0;
/// ...doubling with each further failure, up to this.
pub const KEYSET_RETRY_MAX_SECONDS: f64 = 60.0;

/// How long to wait after the `failures`-th consecutive failed fetch (1-based): the ceiling is
/// `min(max, initial·2^(failures-1))` and the wait is uniform over its upper half
/// (`unit` in `[0, 1)`), so it is never near zero and never in lockstep across nodes.
pub fn keyset_retry_delay(failures: u32, unit: f64) -> f64 {
    let ceiling = KEYSET_RETRY_MAX_SECONDS
        .min(KEYSET_RETRY_INITIAL_SECONDS * 2f64.powi(failures.saturating_sub(1).min(16) as i32));
    ceiling * (0.5 + 0.5 * unit)
}

/// base64url as PyJWT decodes it: padding optional, unused trailing bits ignored.
/// (PyJWT also skips characters outside the alphabet; those are refused here.)
const B64: GeneralPurpose = GeneralPurpose::new(
    &URL_SAFE,
    GeneralPurposeConfig::new()
        .with_decode_padding_mode(DecodePaddingMode::Indifferent)
        .with_decode_allow_trailing_bits(true),
);

/// Why a grant is not honoured. The text is safe to log; it never leaves the node.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum GrantError {
    /// The node has no identity or no floor yet.
    #[error("not configured: {0}")]
    NotConfigured(&'static str),
    /// The grant names a key this verifier does not have.
    #[error("unknown key id {0:?}")]
    UnknownKey(String),
    /// Any other reason the grant must not be honoured.
    #[error("refused: {0}")]
    Refused(String),
    /// The key set could not be fetched.
    #[error("key set unavailable: {0}")]
    KeySet(String),
}

fn refused(why: impl Into<String>) -> GrantError {
    GrantError::Refused(why.into())
}

/// The claims inside a grant, canonicalised.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GrantClaims {
    /// Issuer.
    pub iss: String,
    /// The node.
    pub aud: String,
    /// The workspace.
    pub org: String,
    /// The person.
    pub sub: String,
    /// The level they read at.
    pub lvl: Clearance,
    /// The session.
    pub sid: String,
    /// The grant's id.
    pub jti: String,
    /// Issued at (Unix seconds).
    pub iat: i64,
    /// Not before.
    pub nbf: i64,
    /// Expires.
    pub exp: i64,
}

const CLAIMS: [&str; 10] = ["iss", "aud", "org", "sub", "lvl", "sid", "jti", "iat", "nbf", "exp"];

impl GrantClaims {
    /// The `GrantClaims` model: exactly these claims, each of its type.
    pub fn from_json(value: Value) -> Result<Self, FrameError> {
        let bad = |why: &str| FrameError(why.to_string());
        let Value::Object(map) = value else { return Err(bad("claims are not an object")) };
        if let Some(extra) = map.keys().find(|k| !CLAIMS.contains(&k.as_str())) {
            return Err(FrameError(format!("unexpected claim {extra:?}")));
        }
        let string = |k: &str| match map.get(k) {
            Some(Value::String(s)) => Ok(s.clone()),
            _ => Err(FrameError(format!("{k} is not a string"))),
        };
        let uuid = |k: &str| canonical_uuid(&string(k)?).map_err(|_| FrameError(format!("{k} is not a uuid")));
        let int =
            |k: &str| map.get(k).and_then(whole_number).ok_or_else(|| FrameError(format!("{k} is not an integer")));
        Ok(GrantClaims {
            iss: string("iss")?,
            aud: uuid("aud")?,
            org: uuid("org")?,
            sub: uuid("sub")?,
            lvl: Clearance::parse(&string("lvl")?).map_err(|_| bad("lvl is not a level"))?,
            sid: uuid("sid")?,
            jti: string("jti")?,
            iat: int("iat")?,
            nbf: int("nbf")?,
            exp: int("exp")?,
        })
    }
}

/// An Ed25519 public key from a key set.
#[derive(Clone, PartialEq, Eq)]
pub struct PublicKey([u8; 32]);

impl std::fmt::Debug for PublicKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PublicKey(..)")
    }
}

impl PublicKey {
    /// A key from its 32 raw bytes.
    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        PublicKey(bytes)
    }

    fn verifies(&self, message: &[u8], signature: &[u8]) -> bool {
        ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, &self.0).verify(message, signature).is_ok()
    }
}

/// A key set document that could not be read at all.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("unreadable key set: {0}")]
pub struct JwksError(pub String);

/// `keys_from_jwks`: `{kid: key}` for each Ed25519 signing key, skipping anything else.
///
/// Skipped: an entry that is not an object, not `kty: OKP` + `crv: Ed25519`, whose `alg` is
/// present and not `EdDSA` (`null` included), without a non-empty string `kid`, or a private
/// JWK (one with `d`). As in PyJWT, a matching entry whose key does not parse (no `x`, not
/// 32 bytes of base64url) makes the whole document unreadable, and so does a document that
/// is not an object or whose `keys` is null or a number.
pub fn keys_from_jwks(jwks: &Value) -> Result<HashMap<String, PublicKey>, JwksError> {
    let bad = |why: &str| JwksError(why.to_string());
    let Value::Object(doc) = jwks else { return Err(bad("not an object")) };
    let entries: Vec<&Value> = match doc.get("keys") {
        None => Vec::new(),
        Some(Value::Array(items)) => items.iter().collect(),
        // Python iterates a string's characters and a dict's keys: none is a Mapping.
        Some(Value::String(_)) | Some(Value::Object(_)) => Vec::new(),
        Some(_) => return Err(bad("keys is not iterable")),
    };
    let mut out = HashMap::new();
    for entry in entries {
        let Value::Object(e) = entry else { continue };
        let is = |k: &str, v: &str| e.get(k).and_then(Value::as_str) == Some(v);
        if !is("kty", "OKP") || !is("crv", "Ed25519") {
            continue;
        }
        if e.contains_key("alg") && !is("alg", ALGORITHM) {
            continue;
        }
        let Some(kid) = e.get("kid").and_then(Value::as_str).filter(|k| !k.is_empty()) else { continue };
        let decode = |field: &str| -> Result<Vec<u8>, JwksError> {
            let text = e.get(field).and_then(Value::as_str).ok_or_else(|| bad("key parameter is not a string"))?;
            B64.decode(text).map_err(|_| bad("key parameter is not base64url"))
        };
        if !e.contains_key("x") {
            return Err(bad("OKP key without x"));
        }
        let x = decode("x")?;
        if e.contains_key("d") {
            // A private key: PyJWT parses it, and keys_from_jwks then skips it.
            if decode("d")?.len() != 32 {
                return Err(bad("private key is not 32 bytes"));
            }
            continue;
        }
        let x: [u8; 32] = x.try_into().map_err(|_| bad("public key is not 32 bytes"))?;
        out.insert(kid.to_string(), PublicKey(x));
    }
    Ok(out)
}

/// What this node pins from its registration (`SWARM_ORG_ID`, `SWARM_NODE_ID`,
/// `SWARM_GRANT_ISSUER`), compared exactly as written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeIdentity {
    /// The workspace.
    pub org_id: String,
    /// This node.
    pub node_id: String,
    /// The grants' issuer.
    pub issuer: String,
}

impl NodeIdentity {
    /// From the environment the agent starts the aligner with; None if any is missing.
    pub fn from_environment() -> Option<Self> {
        let get = |name: &str| std::env::var(name).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
        Some(NodeIdentity {
            org_id: get("SWARM_ORG_ID")?,
            node_id: get("SWARM_NODE_ID")?,
            issuer: get("SWARM_GRANT_ISSUER")?,
        })
    }
}

fn segment(text: &str) -> Result<Vec<u8>, GrantError> {
    B64.decode(text).map_err(|_| refused("malformed grant: bad base64url"))
}

fn object(bytes: &[u8], what: &str) -> Result<Map<String, Value>, GrantError> {
    match serde_json::from_slice::<Value>(bytes) {
        Ok(Value::Object(map)) => Ok(map),
        _ => Err(refused(format!("malformed grant: {what} is not a JSON object"))),
    }
}

/// `verify_grant`: verify one grant for this node against `keys`, at `now` (Unix seconds).
pub fn verify_grant(
    token: &str,
    keys: &HashMap<String, PublicKey>,
    identity: &NodeIdentity,
    floor: Clearance,
    now: f64,
    leeway: f64,
) -> Result<GrantClaims, GrantError> {
    let parts: Vec<&str> = token.split('.').collect();
    let [h, p, s] = parts[..] else { return Err(refused("malformed grant: not three segments")) };
    let header = object(&segment(h)?, "header")?;
    let payload_bytes = segment(p)?;
    let signature = segment(s)?;
    if header.contains_key("crit") {
        return Err(refused("malformed grant: critical header extensions are not supported"));
    }
    if header.get("kid").is_some_and(|k| !k.is_string()) {
        return Err(refused("malformed grant: kid is not a string"));
    }
    if header.get("b64") == Some(&Value::Bool(false)) {
        return Err(refused("unencoded payloads are not supported"));
    }
    if header.get("alg").and_then(Value::as_str) != Some(ALGORITHM) {
        return Err(refused(format!("refused algorithm {:?}", header.get("alg"))));
    }
    let kid = header.get("kid").and_then(Value::as_str).unwrap_or("");
    if kid.is_empty() {
        return Err(refused("grant has no key id"));
    }
    let key = keys.get(kid).ok_or_else(|| GrantError::UnknownKey(kid.to_string()))?;
    let signing_input = &token[..h.len() + 1 + p.len()];
    if !key.verifies(signing_input.as_bytes(), &signature) {
        return Err(refused("invalid grant: bad signature"));
    }

    let payload = object(&payload_bytes, "payload")?;
    for claim in ["iss", "aud", "exp", "nbf", "iat", "sub"] {
        if payload.get(claim).is_none_or(Value::is_null) {
            return Err(refused(format!("invalid grant: missing {claim}")));
        }
    }
    let time = |k: &str| {
        payload.get(k).and_then(whole_number).ok_or_else(|| refused(format!("invalid grant: {k} is not an integer")))
    };
    if time("nbf")? as f64 > now + leeway {
        return Err(refused("invalid grant: not yet valid"));
    }
    if time("exp")? as f64 <= now - leeway {
        return Err(refused("invalid grant: expired"));
    }
    if payload.get("iss").and_then(Value::as_str) != Some(identity.issuer.as_str()) {
        return Err(refused("invalid grant: another issuer"));
    }
    let audience_holds_node = match payload.get("aud") {
        Some(Value::String(a)) => a == &identity.node_id,
        Some(Value::Array(items)) => {
            if !items.iter().all(Value::is_string) {
                return Err(refused("invalid grant: aud holds a non-string"));
            }
            items.iter().any(|a| a.as_str() == Some(identity.node_id.as_str()))
        }
        _ => return Err(refused("invalid grant: aud is not a string or list")),
    };
    if !audience_holds_node {
        return Err(refused("invalid grant: another node"));
    }
    for claim in ["sub", "jti"] {
        if payload.get(claim).is_some_and(|v| !v.is_string()) {
            return Err(refused(format!("invalid grant: {claim} is not a string")));
        }
    }
    let claims = GrantClaims::from_json(Value::Object(payload))
        .map_err(|e| refused(format!("grant claims are malformed: {}", e.0)))?;
    if claims.org != identity.org_id {
        return Err(refused("grant is for another org"));
    }
    if claims.lvl < floor {
        return Err(refused(format!("grant level {} is below this node's floor {floor}", claims.lvl)));
    }
    Ok(claims)
}

/// A boxed future, for the fetch traits.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Where the verifier gets its key sets.
pub trait KeySetSource: Send + Sync {
    /// The platform set (`JWKS_PATH`).
    fn platform(&self) -> BoxFuture<'_, Result<Value, String>>;
    /// The workspace's own set (`JWKS_PATH/{org}`): `Ok(None)` when it has none (a 404).
    /// `None` from the method itself: this source has no workspace set at all.
    fn workspace(&self) -> Option<BoxFuture<'_, Result<Option<Value>, String>>>;
}

/// The key sets over HTTP, as `GrantVerifier.from_environment` fetches them (10 s timeout).
#[derive(Debug, Clone)]
pub struct HttpKeySets {
    client: reqwest::Client,
    url: String,
    org_id: String,
}

impl HttpKeySets {
    /// The sets published by the server at `server_url`, for the workspace `org_id`.
    pub fn new(server_url: &str, org_id: &str) -> Result<Self, String> {
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(10))
            .build()
            .map_err(|e| e.to_string())?;
        Ok(HttpKeySets {
            client,
            url: format!("{}{JWKS_PATH}", server_url.trim_end_matches('/')),
            org_id: org_id.to_string(),
        })
    }

    async fn get(&self, url: String, missing_is_none: bool) -> Result<Option<Value>, String> {
        let resp = self.client.get(url).send().await.map_err(|e| e.to_string())?;
        if missing_is_none && resp.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let resp = resp.error_for_status().map_err(|e| e.to_string())?;
        resp.json::<Value>().await.map(Some).map_err(|e| e.to_string())
    }
}

impl KeySetSource for HttpKeySets {
    fn platform(&self) -> BoxFuture<'_, Result<Value, String>> {
        Box::pin(async move { self.get(self.url.clone(), false).await?.ok_or_else(|| "empty".to_string()) })
    }

    fn workspace(&self) -> Option<BoxFuture<'_, Result<Option<Value>, String>>> {
        Some(Box::pin(async move { self.get(format!("{}/{}", self.url, self.org_id), true).await }))
    }
}

#[derive(Default)]
struct KeyState {
    platform: HashMap<String, PublicKey>,
    workspace: HashMap<String, PublicKey>,
    fetched_at: Option<f64>,
    /// Consecutive failed fetches (every set down), and when the next may be tried.
    failures: u32,
    retry_not_before: f64,
    last_error: String,
}

impl KeyState {
    /// Whether a recent failure forbids fetching yet.
    fn backing_off(&self, now: f64) -> bool {
        self.failures > 0 && now < self.retry_not_before
    }

    /// Both sets; a platform key wins over a workspace key of the same kid.
    fn merged(&self) -> HashMap<String, PublicKey> {
        let mut keys = self.workspace.clone();
        keys.extend(self.platform.iter().map(|(k, v)| (k.clone(), v.clone())));
        keys
    }
}

/// `GrantVerifier`: this node's identity, its floor, and the issuer's keys.
pub struct GrantVerifier {
    identity: NodeIdentity,
    floor: Mutex<Option<Clearance>>,
    keys: tokio::sync::Mutex<KeyState>,
    source: Arc<dyn KeySetSource>,
    clock: Arc<dyn Clock>,
}

impl std::fmt::Debug for GrantVerifier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GrantVerifier").field("identity", &self.identity).field("floor", &self.floor()).finish()
    }
}

impl GrantVerifier {
    /// A verifier for `identity`, fetching keys from `source`. It refuses every grant until
    /// [`configure`](Self::configure) has given it a floor.
    pub fn new(identity: NodeIdentity, source: Arc<dyn KeySetSource>, clock: Arc<dyn Clock>) -> Self {
        GrantVerifier {
            identity,
            floor: Mutex::new(None),
            keys: tokio::sync::Mutex::new(KeyState::default()),
            source,
            clock,
        }
    }

    /// Who this node is.
    pub fn identity(&self) -> &NodeIdentity {
        &self.identity
    }

    /// The floor from the last accepted `node_config`.
    pub fn floor(&self) -> Option<Clearance> {
        *self.floor.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Apply the server's `node_config`. One naming another node, workspace or issuer is
    /// ignored (and logged); returns whether it was applied.
    pub fn configure(&self, config: &NodeConfig) -> bool {
        let id = &self.identity;
        if (config.node_id.as_str(), config.org_id.as_str(), config.issuer.as_str())
            != (id.node_id.as_str(), id.org_id.as_str(), id.issuer.as_str())
        {
            tracing::error!("grants: the server's node_config names another node, workspace or issuer; ignored");
            return false;
        }
        let mut floor = self.floor.lock().unwrap_or_else(|e| e.into_inner());
        if *floor != Some(config.floor) {
            tracing::info!(floor = %config.floor, "grants: this node's floor");
        }
        *floor = Some(config.floor);
        true
    }

    /// Fetch both sets. One that fails keeps its keys; only every set failing is an error.
    async fn refresh(&self, state: &mut KeyState) -> Result<(), GrantError> {
        let mut failures: Vec<String> = Vec::new();
        match self.source.platform().await.and_then(|v| keys_from_jwks(&v).map_err(|e| e.to_string())) {
            Ok(keys) => state.platform = keys,
            Err(e) => {
                tracing::warn!("grants: the server's key set could not be fetched");
                failures.push(e);
            }
        }
        let mut sources = 1;
        if let Some(fetch) = self.source.workspace() {
            sources = 2;
            let parsed = fetch.await.and_then(|v| match v {
                None => Ok(HashMap::new()),
                Some(v) => keys_from_jwks(&v).map_err(|e| e.to_string()),
            });
            match parsed {
                Ok(keys) => state.workspace = keys,
                Err(e) => {
                    tracing::warn!("grants: the workspace's key set could not be fetched");
                    failures.push(e);
                }
            }
        }
        if failures.len() == sources {
            let error = failures.swap_remove(0);
            state.failures = state.failures.saturating_add(1);
            let wait = keyset_retry_delay(state.failures, crate::clock::random_unit());
            state.retry_not_before = self.clock.monotonic() + wait;
            state.last_error = error.clone();
            tracing::warn!(
                failures = state.failures,
                retry_in = wait,
                "grants: key fetch failed; not retrying until then"
            );
            return Err(GrantError::KeySet(error));
        }
        state.failures = 0;
        state.fetched_at = Some(self.clock.monotonic());
        tracing::info!(
            platform = state.platform.len(),
            workspace = state.workspace.len(),
            "grants: signing keys fetched"
        );
        Ok(())
    }

    /// The grant's claims, or why it must not be served.
    pub async fn verify(&self, token: &str) -> Result<GrantClaims, GrantError> {
        let floor = self.floor().ok_or(GrantError::NotConfigured("no node_config from the server yet"))?;
        let mut state = self.keys.lock().await;
        let stale = state.fetched_at.is_none_or(|t| self.clock.monotonic() - t > JWKS_MAX_AGE_SECONDS);
        if stale {
            if state.backing_off(self.clock.monotonic()) {
                return Err(GrantError::KeySet(state.last_error.clone()));
            }
            self.refresh(&mut state).await?;
        }
        let check = |state: &KeyState| {
            verify_grant(token, &state.merged(), &self.identity, floor, self.clock.unix(), LEEWAY_SECONDS)
        };
        match check(&state) {
            Err(GrantError::UnknownKey(kid)) => {
                let recently =
                    state.fetched_at.is_some_and(|t| self.clock.monotonic() - t < UNKNOWN_KID_REFRESH_SECONDS);
                if recently || state.backing_off(self.clock.monotonic()) {
                    return Err(GrantError::UnknownKey(kid));
                }
                self.refresh(&mut state).await?;
                check(&state)
            }
            other => other,
        }
    }
}

#[cfg(test)]
mod tests;
