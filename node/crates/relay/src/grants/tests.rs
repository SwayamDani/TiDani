#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::sync::atomic::{AtomicUsize, Ordering};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::json;

use super::*;
use crate::testing::{jwk, now, pair, shared_json, sign, TestClock};

// ---------------------------------------------------------------------------------------
// Helpers: an issuer that signs as the server does
// ---------------------------------------------------------------------------------------

const ORG: &str = "6f1c2a4e-8b3d-4c5e-9f70-1a2b3c4d5e6f";
const NODE: &str = "5b6c7d8e-9f0a-4b1c-8d2e-3f4a5b6c7d8e";
const OTHER: &str = "11111111-2222-4333-8444-555555555555";
const USER: &str = "3e2d1c0b-a987-4654-b321-0fedcba98765";
const SESSION: &str = "7e8f9a0b-1c2d-4e3f-8a4b-5c6d7e8f9a0b";
const ISSUER: &str = "swarm-server";

fn identity() -> NodeIdentity {
    NodeIdentity { org_id: ORG.into(), node_id: NODE.into(), issuer: ISSUER.into() }
}

/// The issuer: its keys and its JWKS endpoint, as the node sees them.
struct Issuer {
    keys: Mutex<Vec<(String, [u8; 32])>>,
    fetches: AtomicUsize,
    down: Mutex<bool>,
}

impl Issuer {
    fn new(kid: &str, seed: u8) -> Arc<Self> {
        Arc::new(Issuer {
            keys: Mutex::new(vec![(kid.into(), [seed; 32])]),
            fetches: AtomicUsize::new(0),
            down: Mutex::new(false),
        })
    }
    fn add(&self, kid: &str, seed: u8) {
        self.keys.lock().unwrap().push((kid.into(), [seed; 32]));
    }
    fn jwks(&self) -> Result<Value, String> {
        self.fetches.fetch_add(1, Ordering::SeqCst);
        if *self.down.lock().unwrap() {
            return Err("down".into());
        }
        let keys: Vec<Value> = self.keys.lock().unwrap().iter().map(|(kid, seed)| jwk(kid, &pair(*seed))).collect();
        Ok(json!({ "keys": keys }))
    }
    fn seed(&self, kid: &str) -> [u8; 32] {
        self.keys.lock().unwrap().iter().find(|(k, _)| k == kid).map(|(_, s)| *s).unwrap()
    }
    fn grant(&self, kid: &str, patch: Value) -> String {
        let n = now();
        let mut claims = json!({"iss": ISSUER, "aud": NODE, "org": ORG, "sub": USER, "lvl": "M", "sid": SESSION,
                                "jti": "0123456789abcdef", "iat": n, "nbf": n, "exp": n + 60});
        for (k, v) in patch.as_object().unwrap() {
            if v.is_null() {
                claims.as_object_mut().unwrap().remove(k);
            } else {
                claims[k] = v.clone();
            }
        }
        sign(&json!({"alg": "EdDSA", "kid": kid, "typ": "JWT"}), &claims, &pair(self.seed(kid)))
    }
}

/// A platform issuer and, optionally, the workspace's own.
struct Sets {
    platform: Arc<Issuer>,
    workspace: Option<Arc<Issuer>>,
    has_workspace_source: bool,
}

impl KeySetSource for Sets {
    fn platform(&self) -> BoxFuture<'_, Result<Value, String>> {
        Box::pin(async move { self.platform.jwks() })
    }
    fn workspace(&self) -> Option<BoxFuture<'_, Result<Option<Value>, String>>> {
        if !self.has_workspace_source {
            return None;
        }
        Some(Box::pin(async move {
            match &self.workspace {
                None => Ok(None),
                Some(w) => w.jwks().map(Some),
            }
        }))
    }
}

fn verifier_with(
    platform: &Arc<Issuer>,
    workspace: Option<&Arc<Issuer>>,
    clock: &Arc<TestClock>,
    both: bool,
) -> GrantVerifier {
    let sets = Sets { platform: platform.clone(), workspace: workspace.cloned(), has_workspace_source: both };
    let v = GrantVerifier::new(identity(), Arc::new(sets), clock.clone());
    assert!(v.configure(&config(ORG, NODE, "B", ISSUER)));
    v
}

fn verifier(platform: &Arc<Issuer>, clock: &Arc<TestClock>) -> GrantVerifier {
    verifier_with(platform, None, clock, false)
}

fn config(org: &str, node: &str, floor: &str, issuer: &str) -> NodeConfig {
    crate::frames::from_value(
        json!({"type": "node_config", "org_id": org, "node_id": node, "floor": floor, "issuer": issuer}),
    )
    .unwrap()
}

// ---------------------------------------------------------------------------------------
// The shared vectors (the TypeScript verifier passes them too)
// ---------------------------------------------------------------------------------------

#[test]
fn every_shared_grant_vector_has_its_outcome() {
    let v = shared_json("vectors/grants.json");
    let ctx = &v["verify"]["context"];
    let keys = keys_from_jwks(&v["jwks"]).unwrap();
    let identity = NodeIdentity {
        org_id: ctx["org_id"].as_str().unwrap().into(),
        node_id: ctx["node_id"].as_str().unwrap().into(),
        issuer: ctx["issuer"].as_str().unwrap().into(),
    };
    let leeway = ctx["leeway_seconds"].as_f64().unwrap();
    let cases = v["verify"]["cases"].as_array().unwrap();
    assert!(cases.len() >= 40);
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let floor = Clearance::parse(case.get("floor").unwrap_or(&ctx["floor"]).as_str().unwrap()).unwrap();
        let outcome = verify_grant(case["token"].as_str().unwrap(), &keys, &identity, floor, now() as f64, leeway);
        let (got, claims) = match outcome {
            Ok(c) => ("ok", Some(serde_json::to_value(c).unwrap())),
            Err(GrantError::UnknownKey(_)) => ("unknown_key", None),
            Err(_) => ("refused", None),
        };
        assert_eq!(got, case["outcome"].as_str().unwrap(), "{name}");
        assert_eq!(claims.as_ref(), case.get("claims"), "{name}");
    }
}

#[test]
fn signing_reproduces_the_shared_tokens() {
    let v = shared_json("vectors/grants.json");
    for case in v["sign"].as_array().unwrap() {
        let kid = case["kid"].as_str().unwrap();
        let seed = v["keys"][kid]["seed"].as_str().unwrap();
        let seed: Vec<u8> = (0..32).map(|i| u8::from_str_radix(&seed[2 * i..2 * i + 2], 16).unwrap()).collect();
        let key = pair(seed.try_into().unwrap());
        // In the claims' own order, which is GrantClaims' field order.
        let claims = serde_json::to_value(GrantClaims::from_json(case["claims"].clone()).unwrap()).unwrap();
        let h = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&json!({"alg": "EdDSA", "kid": kid, "typ": "JWT"})).unwrap());
        let p = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&GrantClaims::from_json(claims).unwrap()).unwrap());
        let sig = key.sign(format!("{h}.{p}").as_bytes());
        let token = format!("{h}.{p}.{}", URL_SAFE_NO_PAD.encode(sig.as_ref()));
        assert_eq!(token, case["token"].as_str().unwrap(), "{}", case["name"]);
        assert_eq!(jwk(kid, &key), v["keys"][kid]["jwk"]);
    }
}

#[test]
fn every_shared_jwks_vector_yields_its_kids() {
    let v = shared_json("vectors/grants.json");
    for case in v["jwks_parse"].as_array().unwrap() {
        let mut kids: Vec<String> = keys_from_jwks(&case["jwks"]).unwrap().into_keys().collect();
        kids.sort();
        let expected: Vec<String> =
            case["kids"].as_array().unwrap().iter().map(|k| k.as_str().unwrap().to_string()).collect();
        assert_eq!(kids, expected, "{}", case["name"]);
    }
}

#[test]
fn a_key_set_python_cannot_read_is_an_error_not_an_empty_set() {
    let key = jwk("k", &pair([1; 32]));
    let mut no_x = key.clone();
    no_x.as_object_mut().unwrap().remove("x");
    let mut short = key.clone();
    short["x"] = json!("AAAA");
    for doc in [json!([]), json!({"keys": null}), json!({"keys": 5}), json!({"keys": [no_x]}), json!({"keys": [short]})]
    {
        assert!(keys_from_jwks(&doc).is_err(), "{doc}");
    }
    for doc in [json!({}), json!({"keys": "abc"}), json!({"keys": {"a": 1}})] {
        assert!(keys_from_jwks(&doc).unwrap().is_empty(), "{doc}");
    }
}

// ---------------------------------------------------------------------------------------
// One test per rejection, through the verifier (P4.6)
// ---------------------------------------------------------------------------------------

async fn outcome(issuer: &Arc<Issuer>, token: &str) -> Result<GrantClaims, GrantError> {
    verifier(issuer, &TestClock::new()).verify(token).await
}

async fn assert_refused(issuer: &Arc<Issuer>, token: &str) {
    match outcome(issuer, token).await {
        Err(GrantError::Refused(_)) => {}
        other => panic!("expected a refusal, got {other:?}"),
    }
}

#[tokio::test]
async fn a_valid_grant_is_served_at_its_level() {
    let issuer = Issuer::new("k1", 1);
    let claims = outcome(&issuer, &issuer.grant("k1", json!({}))).await.unwrap();
    assert_eq!((claims.lvl, claims.sid.as_str(), claims.sub.as_str()), (Clearance::parse("M").unwrap(), SESSION, USER));
    let at_floor = outcome(&issuer, &issuer.grant("k1", json!({"lvl": "B"}))).await.unwrap();
    assert_eq!(at_floor.lvl, Clearance::parse("B").unwrap());
}

#[tokio::test]
async fn refused_for_another_node() {
    let i = Issuer::new("k1", 1);
    assert_refused(&i, &i.grant("k1", json!({"aud": OTHER}))).await;
    assert_refused(&i, &i.grant("k1", json!({"aud": NODE.to_uppercase()}))).await;
    assert_refused(&i, &i.grant("k1", json!({"aud": [NODE]}))).await;
    assert_refused(&i, &i.grant("k1", json!({"aud": [NODE, 5]}))).await;
    assert_refused(&i, &i.grant("k1", json!({"aud": null}))).await;
}

#[tokio::test]
async fn refused_for_another_org() {
    let i = Issuer::new("k1", 1);
    assert_refused(&i, &i.grant("k1", json!({"org": OTHER}))).await;
    assert_refused(&i, &i.grant("k1", json!({"org": null}))).await;
    assert!(
        outcome(&i, &i.grant("k1", json!({"org": ORG.to_uppercase()}))).await.is_ok(),
        "the same org, spelled otherwise"
    );
}

#[tokio::test]
async fn refused_for_another_issuer() {
    let i = Issuer::new("k1", 1);
    assert_refused(&i, &i.grant("k1", json!({"iss": "evil"}))).await;
    assert_refused(&i, &i.grant("k1", json!({"iss": 5}))).await;
    assert_refused(&i, &i.grant("k1", json!({"iss": null}))).await;
}

#[tokio::test]
async fn refused_when_expired_or_not_yet_valid_beyond_the_leeway() {
    let i = Issuer::new("k1", 1);
    let n = now();
    assert_refused(&i, &i.grant("k1", json!({"exp": n - 11}))).await;
    assert_refused(&i, &i.grant("k1", json!({"nbf": n + 30}))).await;
    assert!(outcome(&i, &i.grant("k1", json!({"exp": n - 5}))).await.is_ok(), "within the leeway");
    assert!(outcome(&i, &i.grant("k1", json!({"nbf": n + 5}))).await.is_ok(), "within the leeway");
    assert_refused(&i, &i.grant("k1", json!({"exp": null}))).await;
    assert_refused(&i, &i.grant("k1", json!({"nbf": null}))).await;
    assert_refused(&i, &i.grant("k1", json!({"iat": null}))).await;
}

#[tokio::test]
async fn refused_for_times_that_are_not_integers() {
    let i = Issuer::new("k1", 1);
    let n = now();
    assert_refused(&i, &i.grant("k1", json!({"exp": (n + 60) as f64 + 0.5}))).await;
    assert_refused(&i, &i.grant("k1", json!({"iat": n as f64 + 0.5}))).await;
    assert_refused(&i, &i.grant("k1", json!({"exp": (n + 60).to_string()}))).await;
    assert_refused(&i, &i.grant("k1", json!({"nbf": true}))).await;
    assert!(outcome(&i, &i.grant("k1", json!({"exp": (n + 60) as f64}))).await.is_ok(), "a whole float is an integer");
}

#[tokio::test]
async fn refused_for_a_level_below_the_floor_or_unreadable() {
    let i = Issuer::new("k1", 1);
    assert_refused(&i, &i.grant("k1", json!({"lvl": "AZ"}))).await;
    assert_refused(&i, &i.grant("k1", json!({"lvl": "ABC"}))).await;
    assert_refused(&i, &i.grant("k1", json!({"lvl": 5}))).await;
    assert_refused(&i, &i.grant("k1", json!({"lvl": null}))).await;
    assert_eq!(outcome(&i, &i.grant("k1", json!({"lvl": " zz "}))).await.unwrap().lvl, Clearance::MAX);
}

#[tokio::test]
async fn refused_for_malformed_claims() {
    let i = Issuer::new("k1", 1);
    for patch in [
        json!({"sub": "not-a-uuid"}),
        json!({"sub": null}),
        json!({"sub": 5}),
        json!({"sid": null}),
        json!({"sid": "x"}),
        json!({"jti": null}),
        json!({"jti": 5}),
        json!({"extra": 1}),
        json!({"nbf": "soon"}),
    ] {
        assert_refused(&i, &i.grant("k1", patch.clone())).await;
    }
}

#[tokio::test]
async fn refused_for_a_tampered_payload_or_signature() {
    let i = Issuer::new("k1", 1);
    let token = i.grant("k1", json!({"lvl": "B"}));
    let parts: Vec<&str> = token.split('.').collect();
    let raised = URL_SAFE_NO_PAD.encode(
        String::from_utf8(URL_SAFE_NO_PAD.decode(parts[1]).unwrap())
            .unwrap()
            .replace("\"lvl\":\"B\"", "\"lvl\":\"ZZ\""),
    );
    assert_refused(&i, &format!("{}.{raised}.{}", parts[0], parts[2])).await;
    assert_refused(&i, &format!("{}.{}.{}", parts[0], parts[1], &parts[2][..40])).await;
    assert_refused(&i, &format!("{}.{}.", parts[0], parts[1])).await;
    assert_refused(&i, &format!("{}.{}.{}*", parts[0], parts[1], parts[2])).await;
    // A key the issuer publishes, with a signature by another.
    i.add("k2", 2);
    let wrong = sign(&json!({"alg": "EdDSA", "kid": "k2"}), &json!({}), &pair([1; 32]));
    let wrong_sig = wrong.rsplit('.').next().unwrap();
    assert_refused(&i, &format!("{}.{}.{wrong_sig}", parts[0], parts[1])).await;
    // Correct base64 padding is tolerated, as PyJWT tolerates it.
    assert!(outcome(&i, &format!("{token}==")).await.is_ok());
}

#[tokio::test]
async fn refused_for_any_algorithm_but_eddsa() {
    let i = Issuer::new("k1", 1);
    let valid = i.grant("k1", json!({}));
    let payload = valid.split('.').nth(1).unwrap();
    let signature = valid.split('.').nth(2).unwrap();
    for alg in [json!("none"), json!("HS256"), json!("Ed25519"), json!("eddsa"), json!(null)] {
        let header = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&json!({"alg": alg, "kid": "k1"})).unwrap());
        assert_refused(&i, &format!("{header}.{payload}.{signature}")).await;
        assert_refused(&i, &format!("{header}.{payload}.")).await;
    }
    // HS256 keyed with the public key.
    let x = URL_SAFE_NO_PAD.decode(jwk("k1", &pair([1; 32]))["x"].as_str().unwrap()).unwrap();
    let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"HS256","kid":"k1"}"#);
    let mac =
        ring::hmac::sign(&ring::hmac::Key::new(ring::hmac::HMAC_SHA256, &x), format!("{header}.{payload}").as_bytes());
    assert_refused(&i, &format!("{header}.{payload}.{}", URL_SAFE_NO_PAD.encode(mac.as_ref()))).await;
}

#[tokio::test]
async fn refused_for_a_header_without_a_usable_kid_or_with_extensions() {
    let i = Issuer::new("k1", 1);
    let claims = json!({"iss": ISSUER, "aud": NODE, "org": ORG, "sub": USER, "lvl": "M", "sid": SESSION,
                        "jti": "j", "iat": now(), "nbf": now(), "exp": now() + 60});
    let key = pair([1; 32]);
    for header in [
        json!({"alg": "EdDSA"}),
        json!({"alg": "EdDSA", "kid": ""}),
        json!({"alg": "EdDSA", "kid": 5}),
        json!({"alg": "EdDSA", "kid": "k1", "crit": ["exp"]}),
        json!({"alg": "EdDSA", "kid": "k1", "b64": false}),
    ] {
        assert_refused(&i, &sign(&header, &claims, &key)).await;
    }
    assert!(outcome(&i, &sign(&json!({"alg": "EdDSA", "kid": "k1", "b64": true}), &claims, &key)).await.is_ok());
}

#[tokio::test]
async fn refused_for_garbage() {
    let i = Issuer::new("k1", 1);
    for token in ["", "not-a-jwt", "a.b", "a.b.c.d", "....", "eyJ.x.y", " a.b.c"] {
        assert_refused(&i, token).await;
    }
    let payload_not_object = sign(&json!({"alg": "EdDSA", "kid": "k1"}), &json!([1]), &pair([1; 32]));
    assert_refused(&i, &payload_not_object).await;
}

#[tokio::test]
async fn an_unknown_kid_is_its_own_error() {
    let i = Issuer::new("k1", 1);
    let rogue = sign(&json!({"alg": "EdDSA", "kid": "rogue"}), &json!({}), &pair([9; 32]));
    assert!(matches!(outcome(&i, &rogue).await, Err(GrantError::UnknownKey(k)) if k == "rogue"));
}

#[tokio::test]
async fn nothing_is_accepted_before_the_server_sent_the_floor() {
    let i = Issuer::new("k1", 1);
    let v = GrantVerifier::new(
        identity(),
        Arc::new(Sets { platform: i.clone(), workspace: None, has_workspace_source: false }),
        TestClock::new(),
    );
    assert!(matches!(v.verify(&i.grant("k1", json!({}))).await, Err(GrantError::NotConfigured(_))));
    assert_eq!(i.fetches.load(Ordering::SeqCst), 0, "nothing is fetched for a node that serves nothing");
}

// ---------------------------------------------------------------------------------------
// Keys and config
// ---------------------------------------------------------------------------------------

#[tokio::test]
async fn a_rotated_key_is_fetched_on_first_sight() {
    let (i, clock) = (Issuer::new("k1", 1), TestClock::new());
    let v = verifier(&i, &clock);
    v.verify(&i.grant("k1", json!({}))).await.unwrap();
    i.add("k2", 2);
    clock.advance(UNKNOWN_KID_REFRESH_SECONDS + 1.0);
    assert_eq!(v.verify(&i.grant("k2", json!({}))).await.unwrap().sid, SESSION);
    assert_eq!(i.fetches.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn unknown_kids_cannot_make_the_node_hammer_the_server() {
    let (i, clock) = (Issuer::new("k1", 1), TestClock::new());
    let v = verifier(&i, &clock);
    v.verify(&i.grant("k1", json!({}))).await.unwrap();
    let rogue = sign(&json!({"alg": "EdDSA", "kid": "rogue"}), &json!({}), &pair([9; 32]));
    for _ in 0..5 {
        assert!(matches!(v.verify(&rogue).await, Err(GrantError::UnknownKey(_))));
    }
    assert_eq!(i.fetches.load(Ordering::SeqCst), 1);
    clock.advance(UNKNOWN_KID_REFRESH_SECONDS + 1.0);
    assert!(matches!(v.verify(&rogue).await, Err(GrantError::UnknownKey(_))));
    assert_eq!(i.fetches.load(Ordering::SeqCst), 2, "one re-fetch once the limit has passed, then the same answer");
}

#[tokio::test]
async fn keys_are_refreshed_when_stale() {
    let (i, clock) = (Issuer::new("k1", 1), TestClock::new());
    let v = verifier(&i, &clock);
    v.verify(&i.grant("k1", json!({}))).await.unwrap();
    clock.advance(JWKS_MAX_AGE_SECONDS - 1.0);
    v.verify(&i.grant("k1", json!({}))).await.unwrap();
    assert_eq!(i.fetches.load(Ordering::SeqCst), 1);
    clock.advance(2.0);
    v.verify(&i.grant("k1", json!({}))).await.unwrap();
    assert_eq!(i.fetches.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn a_stale_set_that_cannot_be_fetched_refuses_every_grant() {
    let (i, clock) = (Issuer::new("k1", 1), TestClock::new());
    let v = verifier(&i, &clock);
    v.verify(&i.grant("k1", json!({}))).await.unwrap();
    *i.down.lock().unwrap() = true;
    clock.advance(JWKS_MAX_AGE_SECONDS + 1.0);
    assert!(matches!(v.verify(&i.grant("k1", json!({}))).await, Err(GrantError::KeySet(_))));
    assert!(
        matches!(v.verify(&i.grant("k1", json!({}))).await, Err(GrantError::KeySet(_))),
        "and, inside the backoff, does not fetch again"
    );
    assert_eq!(i.fetches.load(Ordering::SeqCst), 2);
}

#[test]
fn the_key_fetch_retry_delay_doubles_to_a_cap_and_is_jittered() {
    let ceilings = [1.0, 2.0, 4.0, 8.0, 16.0, 32.0, 60.0, 60.0];
    for (i, ceiling) in ceilings.iter().enumerate() {
        let n = i as u32 + 1;
        assert_eq!(keyset_retry_delay(n, 1.0), *ceiling, "failure {n}");
        assert_eq!(keyset_retry_delay(n, 0.0), ceiling / 2.0, "failure {n}");
    }
    assert_eq!(keyset_retry_delay(u32::MAX, 1.0), KEYSET_RETRY_MAX_SECONDS);
    assert!(keyset_retry_delay(1, 0.0) > 0.0);
}

#[tokio::test]
async fn failed_key_fetches_are_not_repeated_per_request_and_grants_stay_refused() {
    let (i, clock) = (Issuer::new("k1", 1), TestClock::new());
    let v = verifier(&i, &clock);
    v.verify(&i.grant("k1", json!({}))).await.unwrap();
    *i.down.lock().unwrap() = true;
    clock.advance(JWKS_MAX_AGE_SECONDS + 1.0);
    let before = i.fetches.load(Ordering::SeqCst);
    for _ in 0..20 {
        assert!(matches!(v.verify(&i.grant("k1", json!({}))).await, Err(GrantError::KeySet(_))));
    }
    assert_eq!(i.fetches.load(Ordering::SeqCst), before + 1, "twenty refused grants, one fetch");
    // Past the longest possible first wait, one more try; and the wait has grown.
    clock.advance(KEYSET_RETRY_INITIAL_SECONDS + 0.1);
    assert!(v.verify(&i.grant("k1", json!({}))).await.is_err());
    assert_eq!(i.fetches.load(Ordering::SeqCst), before + 2);
    for _ in 0..20 {
        assert!(v.verify(&i.grant("k1", json!({}))).await.is_err());
    }
    assert_eq!(i.fetches.load(Ordering::SeqCst), before + 2);
    // However long the outage, the cap bounds the wait.
    clock.advance(KEYSET_RETRY_MAX_SECONDS + 0.1);
    assert!(v.verify(&i.grant("k1", json!({}))).await.is_err());
    assert_eq!(i.fetches.load(Ordering::SeqCst), before + 3);
}

#[tokio::test]
async fn a_successful_fetch_resets_the_key_fetch_backoff() {
    let (i, clock) = (Issuer::new("k1", 1), TestClock::new());
    let v = verifier(&i, &clock);
    v.verify(&i.grant("k1", json!({}))).await.unwrap();
    *i.down.lock().unwrap() = true;
    for _ in 0..4 {
        clock.advance(JWKS_MAX_AGE_SECONDS + 1.0);
        assert!(v.verify(&i.grant("k1", json!({}))).await.is_err());
        clock.advance(KEYSET_RETRY_MAX_SECONDS + 1.0);
    }
    *i.down.lock().unwrap() = false;
    v.verify(&i.grant("k1", json!({}))).await.unwrap();
    *i.down.lock().unwrap() = true;
    clock.advance(JWKS_MAX_AGE_SECONDS + 1.0);
    let before = i.fetches.load(Ordering::SeqCst);
    assert!(v.verify(&i.grant("k1", json!({}))).await.is_err());
    assert!(v.verify(&i.grant("k1", json!({}))).await.is_err());
    assert_eq!(i.fetches.load(Ordering::SeqCst), before + 1);
    clock.advance(KEYSET_RETRY_INITIAL_SECONDS + 0.1);
    assert!(v.verify(&i.grant("k1", json!({}))).await.is_err());
    assert_eq!(i.fetches.load(Ordering::SeqCst), before + 2, "back to the first, short wait");
}

#[tokio::test]
async fn an_unknown_kid_does_not_fetch_during_the_backoff() {
    let (i, clock) = (Issuer::new("k1", 1), TestClock::new());
    let v = verifier(&i, &clock);
    v.verify(&i.grant("k1", json!({}))).await.unwrap();
    clock.advance(UNKNOWN_KID_REFRESH_SECONDS + 1.0);
    *i.down.lock().unwrap() = true;
    let rogue = sign(&json!({"alg": "EdDSA", "kid": "rogue"}), &json!({}), &pair([9; 32]));
    let before = i.fetches.load(Ordering::SeqCst);
    assert!(matches!(v.verify(&rogue).await, Err(GrantError::KeySet(_))));
    for _ in 0..5 {
        assert!(matches!(v.verify(&rogue).await, Err(GrantError::UnknownKey(_))));
    }
    assert_eq!(i.fetches.load(Ordering::SeqCst), before + 1);
    // Grants signed by a key already held still verify while the fetch is backing off.
    v.verify(&i.grant("k1", json!({}))).await.unwrap();
}

#[test]
fn a_config_for_another_node_org_or_issuer_is_ignored() {
    let v = verifier(&Issuer::new("k1", 1), &TestClock::new());
    assert!(!v.configure(&config(OTHER, NODE, "A", ISSUER)));
    assert!(!v.configure(&config(ORG, OTHER, "A", ISSUER)));
    assert!(!v.configure(&config(ORG, NODE, "A", "evil")));
    assert_eq!(v.floor(), Some(Clearance::parse("B").unwrap()));
}

#[tokio::test]
async fn a_raised_floor_takes_effect_at_once() {
    let i = Issuer::new("k1", 1);
    let v = verifier(&i, &TestClock::new());
    assert!(v.configure(&config(ORG, NODE, "Z", ISSUER)));
    assert!(matches!(v.verify(&i.grant("k1", json!({"lvl": "M"}))).await, Err(GrantError::Refused(_))));
}

#[tokio::test]
async fn a_grant_from_either_set_is_accepted() {
    let (platform, workspace, clock) = (Issuer::new("k1", 1), Issuer::new("gk-org", 3), TestClock::new());
    let v = verifier_with(&platform, Some(&workspace), &clock, true);
    assert!(v.verify(&platform.grant("k1", json!({}))).await.is_ok());
    assert!(v.verify(&workspace.grant("gk-org", json!({}))).await.is_ok());
}

#[tokio::test]
async fn no_workspace_set_yet_is_not_an_error() {
    let (platform, clock) = (Issuer::new("k1", 1), TestClock::new());
    let v = verifier_with(&platform, None, &clock, true);
    assert!(v.verify(&platform.grant("k1", json!({}))).await.is_ok());
}

#[tokio::test]
async fn one_set_down_keeps_its_last_keys_and_the_others() {
    for down_platform in [true, false] {
        let (platform, workspace, clock) = (Issuer::new("k1", 1), Issuer::new("gk-org", 3), TestClock::new());
        let v = verifier_with(&platform, Some(&workspace), &clock, true);
        v.verify(&platform.grant("k1", json!({}))).await.unwrap();
        *(if down_platform { &platform } else { &workspace }).down.lock().unwrap() = true;
        clock.advance(JWKS_MAX_AGE_SECONDS + 1.0);
        assert!(v.verify(&platform.grant("k1", json!({}))).await.is_ok());
        assert!(v.verify(&workspace.grant("gk-org", json!({}))).await.is_ok());
    }
}

#[tokio::test]
async fn both_sets_down_is_an_error() {
    let (platform, workspace, clock) = (Issuer::new("k1", 1), Issuer::new("gk-org", 3), TestClock::new());
    *platform.down.lock().unwrap() = true;
    *workspace.down.lock().unwrap() = true;
    let v = verifier_with(&platform, Some(&workspace), &clock, true);
    assert!(matches!(v.verify(&platform.grant("k1", json!({}))).await, Err(GrantError::KeySet(_))));
}

#[tokio::test]
async fn a_workspace_key_never_shadows_a_platform_kid() {
    let (platform, workspace, clock) = (Issuer::new("k1", 1), Issuer::new("k1", 4), TestClock::new());
    let v = verifier_with(&platform, Some(&workspace), &clock, true);
    assert!(v.verify(&platform.grant("k1", json!({}))).await.is_ok());
    assert!(matches!(v.verify(&workspace.grant("k1", json!({}))).await, Err(GrantError::Refused(_))));
}
