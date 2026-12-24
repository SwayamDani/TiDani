//! `node/egress-manifest.json` is the one contract listing everything the node sends off the
//! device (RFC 0002 section 10). These tests keep it true:
//!
//! * (a) every node -> cloud frame type is built fully populated, with a struct literal where
//!   the type allows one (a new field is a compile error here), serialised, and its key paths
//!   must equal the manifest's field set for that frame, both ways;
//! * (b) a real `RelayClient` runs a session against an in-process WebSocket server, and every
//!   text frame it sends must be a manifest frame whose key paths are all listed;
//! * (c) `HttpKeySets` and `HttpClassifications` run against a tiny local HTTP server and every
//!   request (method, path, body key paths, token claims) must be in the manifest;
//! * a source scan fails when the relay crate gains a frame tag or an HTTP caller the manifest
//!   does not name.
//!
//! Key paths: `a.b` object key, `a[]` array (elements `a[].b`), `a{}` a map with free keys
//! (declared by the manifest; its values are not recursed into).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::result_large_err, missing_docs)]

mod common;

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::*;
use futures_util::StreamExt;
use relay::classifications::{
    ClassificationApi, ClassificationSync, HttpClassifications, Manifest, RetagProgress, RulesTarget,
};
use relay::clearance::Clearance;
use relay::clock::SystemClock;
use relay::connect::DeviceKey;
use relay::frames::{
    AlignerRetrieveResponse, LogLine, MatchState, NodeProfile, NodeStats, ProfileBand, RefusalReason, RetrievedChunk,
    StatsBand, Tag, Vertical, V2,
};
use relay::grants::{HttpKeySets, KeySetSource};
use relay::retrieval::{RetrievalPool, DEFAULT_QUEUE, DEFAULT_WORKERS};
use relay::routing::{BloomFilterFrame, CentroidV3, NodeProfileV3, ProfileBandV3, RoutingConfig, RoutingKey, V3};
use serde_json::{json, Map, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::tungstenite::Message;

const MANIFEST: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../egress-manifest.json"));
const RID: &str = "9a8b7c6d-5e4f-4a3b-8c2d-1e0f9a8b7c6d";
/// A valid routing key (32 bytes 0..32, base64url without padding): what the cloud sends.
const ROUTING_KEY: &str = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8";
const RID2: &str = "1a8b7c6d-5e4f-4a3b-8c2d-1e0f9a8b7c6d";

// --------------------------------------------------------------------------------------
// The manifest and key paths
// --------------------------------------------------------------------------------------

fn manifest() -> Value {
    serde_json::from_str(MANIFEST).expect("egress-manifest.json is JSON")
}

fn all_entries(m: &Value) -> Vec<Value> {
    ["unasked", "asked"]
        .iter()
        .flat_map(|s| m[*s].as_array().unwrap_or_else(|| panic!("section {s}")).clone())
        .collect()
}

fn field_paths(entry: &Value) -> BTreeSet<String> {
    entry["fields"].as_array().unwrap().iter().map(|f| f["path"].as_str().unwrap().to_string()).collect()
}

/// True for a JSON frame entry (`name` like `node_stats`), not a control frame or an HTTP call.
fn is_text_frame(entry: &Value) -> bool {
    entry["channel"] == "websocket"
        && entry["on_wire"] != json!(false)
        && entry["refines"].is_null()
        && entry["name"].as_str().is_some_and(|n| n.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'))
}

/// The union of every field the manifest allows in the text frame `name`.
fn allowed_fields(m: &Value, name: &str) -> BTreeSet<String> {
    all_entries(m).iter().filter(|e| is_text_frame(e) && e["name"] == name).flat_map(field_paths).collect()
}

/// The fields of the entry that is the frame's full shape.
fn exhaustive_fields(m: &Value, name: &str) -> BTreeSet<String> {
    let found: Vec<Value> = all_entries(m)
        .into_iter()
        .filter(|e| is_text_frame(e) && e["name"] == name && e["exhaustive_for_frame"] == json!(true))
        .collect();
    assert_eq!(found.len(), 1, "exactly one exhaustive manifest entry for {name}");
    field_paths(&found[0])
}

fn entry_by_id(m: &Value, id: &str) -> Value {
    all_entries(m).into_iter().find(|e| e["id"] == id).unwrap_or_else(|| panic!("manifest has no entry {id}"))
}

/// The map paths (`a[].b{}` -> `a[].b`) among `paths`.
fn map_paths(paths: &BTreeSet<String>) -> BTreeSet<String> {
    paths.iter().filter_map(|p| p.strip_suffix("{}").map(str::to_string)).collect()
}

fn collect(value: &Value, prefix: &str, maps: &BTreeSet<String>, out: &mut BTreeSet<String>) {
    let Value::Object(object) = value else { return };
    for (key, v) in object {
        let path = if prefix.is_empty() { key.clone() } else { format!("{prefix}.{key}") };
        if maps.contains(&path) {
            out.insert(format!("{path}{{}}"));
            continue;
        }
        match v {
            Value::Array(items) => {
                let p = format!("{path}[]");
                out.insert(p.clone());
                for item in items {
                    collect(item, &p, maps, out);
                }
            }
            Value::Object(_) => {
                out.insert(path.clone());
                collect(v, &path, maps, out);
            }
            _ => {
                out.insert(path);
            }
        }
    }
}

fn key_paths(value: &Value, maps: &BTreeSet<String>) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    collect(value, "", maps, &mut out);
    out
}

fn assert_same(frame: &str, produced: &BTreeSet<String>, manifest: &BTreeSet<String>) {
    let extra: Vec<_> = produced.difference(manifest).collect();
    let missing: Vec<_> = manifest.difference(produced).collect();
    assert!(extra.is_empty(), "{frame}: the frame sends fields the manifest does not list: {extra:?}");
    assert!(missing.is_empty(), "{frame}: the manifest lists fields the frame does not send: {missing:?}");
}

// --------------------------------------------------------------------------------------
// (a) Frame types, fully populated
// --------------------------------------------------------------------------------------

fn chunk() -> RetrievedChunk {
    // Struct literal: a new field is a compile error here.
    RetrievedChunk {
        text: "t".into(),
        score: 0.5,
        source: "s".into(),
        chunk_id: "c".into(),
        level: Clearance::parse("A").unwrap(),
        vertical: Vertical::Text,
        metadata: Map::from_iter([("k".to_string(), json!("v")), ("match".to_string(), json!("weak"))]),
    }
}

#[test]
fn retrieve_response_fields_are_the_manifests() {
    let m = manifest();
    let frame = AlignerRetrieveResponse {
        v: V2,
        kind: Tag::default(),
        request_id: RID.into(),
        ok: true,
        results: vec![chunk()],
        source_names: vec!["n".into()],
        error: Some(RefusalReason::NodeError),
        match_state: Some(MatchState::Weak),
    };
    let expected = exhaustive_fields(&m, "retrieve_response");
    let produced = key_paths(&serde_json::to_value(&frame).unwrap(), &map_paths(&expected));
    assert_same("retrieve_response", &produced, &expected);
}

#[test]
fn a_refusal_has_exactly_the_refusal_fields() {
    let m = manifest();
    let expected = field_paths(&entry_by_id(&m, "retrieve_response_refusal"));
    let frame = AlignerRetrieveResponse::refusal(RID, RefusalReason::Busy);
    let produced = key_paths(&serde_json::to_value(&frame).unwrap(), &map_paths(&expected));
    assert_same("retrieve_response (refusal)", &produced, &expected);
    // Everything a refusal can say about why is a fixed word.
    for reason in [
        RefusalReason::GrantRejected,
        RefusalReason::NotConfigured,
        RefusalReason::BadRequest,
        RefusalReason::Busy,
        RefusalReason::NodeError,
    ] {
        let v = serde_json::to_value(AlignerRetrieveResponse::refusal("not a uuid", reason)).unwrap();
        assert_eq!(v["request_id"], "00000000-0000-0000-0000-000000000000");
        assert_eq!((v["results"].clone(), v["source_names"].clone()), (json!([]), json!([])));
    }
}

#[test]
fn node_stats_fields_are_the_manifests() {
    let m = manifest();
    let frame = NodeStats {
        v: V2,
        kind: Tag::default(),
        bands: vec![StatsBand {
            lo: Clearance::parse("A").unwrap(),
            hi: Clearance::parse("B").unwrap(),
            files: [(".md".to_string(), 3u64)].into(),
        }],
    };
    let expected = exhaustive_fields(&m, "node_stats");
    let produced = key_paths(&serde_json::to_value(&frame).unwrap(), &map_paths(&expected));
    assert_same("node_stats", &produced, &expected);
}

fn filter() -> BloomFilterFrame {
    BloomFilterFrame { key_id: "k1".into(), tokenizer_version: 1, m: 64, k: 3, bits: "AAAA".into() }
}

#[test]
fn node_profile_fields_are_the_manifests() {
    let m = manifest();
    let band = ProfileBandV3 {
        lo: Clearance::parse("A").unwrap(),
        hi: Clearance::parse("B").unwrap(),
        centroids: vec![CentroidV3 { c: "AAAAAA".into(), n: 20 }],
        terms: Some(filter()),
        names: Some(filter()),
    };
    let frame = NodeProfileV3 { v: V3, kind: Tag::default(), model: "m".into(), dimension: 4, bands: vec![band] };
    let v2 = NodeProfile {
        v: V2,
        kind: Tag::default(),
        model: "m".into(),
        dimension: 4,
        bands: vec![ProfileBand {
            lo: Clearance::parse("A").unwrap(),
            hi: Clearance::parse("B").unwrap(),
            centroids: vec!["AAAAAA".into()],
        }],
    };
    let expected = exhaustive_fields(&m, "node_profile");
    let maps = map_paths(&expected);
    let (p3, p2) = (
        key_paths(&serde_json::to_value(&frame).unwrap(), &maps),
        key_paths(&serde_json::to_value(&v2).unwrap(), &maps),
    );
    // Both ways for the two versions together; each version within the entry.
    assert_same("node_profile v2 + v3", &p3.union(&p2).cloned().collect(), &expected);
    assert!(p3.iter().all(|p| expected.contains(p)) && p2.iter().all(|p| expected.contains(p)));
    // v3 carries the filters and counts, v2 neither.
    assert!(
        p3.contains("bands[].terms.bits") && p3.contains("bands[].names.bits") && p3.contains("bands[].centroids[].n")
    );
    assert!(!p2.contains("bands[].terms") && !p2.contains("bands[].centroids[].n"));
    // With the owner's `bloom` off the filters are absent: still within the entry.
    let mut bare = serde_json::to_value(&frame).unwrap();
    bare["bands"][0]["terms"] = Value::Null;
    bare["bands"][0]["names"] = Value::Null;
    assert!(key_paths(&bare, &maps).iter().all(|p| expected.contains(p)));
}

#[test]
fn a_routing_key_never_shows_in_debug_output_and_is_not_a_frame_the_node_sends() {
    let frame: RoutingKey = serde_json::from_value(
        json!({"type": "routing_key", "key_id": "k1", "key": ROUTING_KEY, "profile_version": 3}),
    )
    .unwrap();
    frame.check().unwrap();
    let config: RoutingConfig = frame.config();
    for text in [format!("{frame:?}"), format!("{config:?}"), format!("{:?}", Some(&config))] {
        assert!(!text.contains(ROUTING_KEY) && text.contains("<redacted>"), "{text}");
    }
    // The inbound frame is in the manifest's inbound section, not among the frames the node sends.
    let m = manifest();
    let inbound = m["inbound_secrets"].as_array().unwrap();
    assert!(inbound.iter().any(|e| e["name"] == "routing_key" && e["direction"] == "server_to_node"));
    assert!(allowed_fields(&m, "routing_key").is_empty());
    // Its fields are the frame's fields (the contract's, both ways).
    let listed: BTreeSet<String> = field_paths(&inbound[0]);
    let produced = key_paths(
        &json!({"v": 2, "type": "routing_key", "key_id": frame.key_id, "key": frame.key, "profile_version": frame.profile_version}),
        &BTreeSet::new(),
    );
    assert_same("routing_key", &produced, &listed);
}

#[test]
fn log_line_fields_are_the_manifests() {
    let m = manifest();
    // LogLine has a private `type` field: built with its constructor, phase Some.
    let frame = LogLine::new("line".into(), 1.5, Some("ready"));
    let expected = exhaustive_fields(&m, "log_line");
    let produced = key_paths(&serde_json::to_value(&frame).unwrap(), &map_paths(&expected));
    assert_same("log_line", &produced, &expected);
}

// --------------------------------------------------------------------------------------
// (b) A real relay session
// --------------------------------------------------------------------------------------

struct Session {
    token: String,
    path: String,
    query: Option<String>,
    texts: Vec<Value>,
    ping_payload_lens: Vec<usize>,
    close: Option<(u16, String)>,
}

#[tokio::test]
async fn a_real_session_sends_only_what_the_manifest_lists() {
    let m = manifest();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let pool = RetrievalPool::new(DEFAULT_WORKERS, DEFAULT_QUEUE, Duration::from_secs(5)).unwrap();
    let timing = relay::client::Timing {
        ws_ping_interval: Duration::from_millis(100),
        ws_ping_timeout: Duration::from_secs(5),
        ..fast_timing()
    };
    let w = wire(&url, pool, timing, true);
    // Watching the log is off by default (RFC 0002 §10): this session is of one the owner allowed.
    w.controls.set_log_watch(true);
    // A backlog for the log forwarder: one plain line, one ready line.
    w.logs.record("a line".into(), 1.0);
    w.logs.record_ready(2.0);
    let client = w.client.clone();
    let run = tokio::spawn(async move { client.run().await });

    let (stream, _) = tokio::time::timeout(Duration::from_secs(5), listener.accept()).await.unwrap().unwrap();
    let seen = Arc::new(Mutex::new((String::new(), String::new(), None::<String>)));
    let seen2 = seen.clone();
    let callback = move |req: &Request, mut resp: Response| -> Result<Response, ErrorResponse> {
        let offered = req.headers().get("Sec-WebSocket-Protocol").unwrap().to_str().unwrap().to_string();
        *seen2.lock().unwrap() = (offered.clone(), req.uri().path().to_string(), req.uri().query().map(str::to_string));
        resp.headers_mut().insert("Sec-WebSocket-Protocol", offered.parse().unwrap());
        Ok(resp)
    };
    let mut ws = tokio_tungstenite::accept_hdr_async(stream, callback).await.unwrap();
    let (token, path, query) = seen.lock().unwrap().clone();

    use futures_util::SinkExt;
    for text in [
        node_config("B"),
        retrieve_frame(RID, "M", "revenue"),
        retrieve_frame(RID2, "A", "below the floor"),
        r#"{"type": "ping"}"#.to_string(),
        r#"{"type": "watch_start"}"#.to_string(),
        json!({"type": "routing_key", "v": 2, "key_id": "k1", "key": ROUTING_KEY, "profile_version": 3}).to_string(),
    ] {
        ws.send(Message::text(text)).await.unwrap();
    }

    let count = |texts: &[Value], t: &str| texts.iter().filter(|f| f["type"] == t).count();
    let mut texts: Vec<Value> = Vec::new();
    let mut ping_payload_lens = Vec::new();
    let mut flipped = false;
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    loop {
        assert!(std::time::Instant::now() < deadline, "the session did not produce every frame in time: {texts:?}");
        let done = count(&texts, "pong") >= 1
            && count(&texts, "retrieve_response") >= 2
            && count(&texts, "ping") >= 1
            && count(&texts, "log_line") >= 2
            && count(&texts, "node_stats") >= 2
            && count(&texts, "node_profile") >= 2
            && !ping_payload_lens.is_empty();
        if done {
            break;
        }
        // After a v3 profile with its filters has gone out (the routing_key made it).
        let v3_seen =
            texts.iter().any(|f| f["type"] == "node_profile" && f["v"] == 3 && f["bands"][0]["terms"].is_object());
        if !flipped && count(&texts, "node_stats") >= 1 && v3_seen {
            // The empty forms the owner's switches send.
            w.controls.set_stats(false);
            w.controls.set_profile(false);
            flipped = true;
        }
        match tokio::time::timeout(Duration::from_secs(5), ws.next()).await.unwrap().unwrap().unwrap() {
            Message::Text(t) => texts.push(serde_json::from_str(&t).unwrap()),
            Message::Ping(p) => ping_payload_lens.push(p.len()),
            _ => {}
        }
    }
    w.client.stop();
    let mut close = None;
    while let Ok(Some(Ok(msg))) = tokio::time::timeout(Duration::from_secs(5), ws.next()).await {
        match msg {
            Message::Text(t) => texts.push(serde_json::from_str(&t).unwrap()),
            Message::Close(Some(f)) => {
                close = Some((u16::from(f.code), f.reason.to_string()));
                break;
            }
            _ => {}
        }
    }
    let _ = tokio::time::timeout(Duration::from_secs(5), run).await;
    let session = Session { token, path, query, texts, ping_payload_lens, close };

    // The handshake.
    let connect = entry_by_id(&m, "relay_connect");
    assert_eq!(session.path, "/relay/aligner");
    assert!(session.query.is_none(), "no credential in the URL");
    let claims = verified_connect_claims(&session.token);
    let claim_names: BTreeSet<String> = claims.as_object().unwrap().keys().cloned().collect();
    let manifest_claims: BTreeSet<String> =
        connect["claims"].as_array().unwrap().iter().map(|c| c.as_str().unwrap().to_string()).collect();
    assert_eq!(claim_names, manifest_claims, "the connect token's claims are the manifest's");
    let mut listed = field_paths(&connect);
    assert!(listed.remove("Sec-WebSocket-Protocol"));
    assert_eq!(listed, manifest_claims, "the manifest's claim fields are its claim list");

    // Control frames.
    assert!(session.ping_payload_lens.iter().all(|n| *n == 8), "WebSocket pings carry 8 bytes");
    assert_eq!(session.close, Some((1000, String::new())), "an orderly goodbye");

    // Every text frame.
    assert!(session.texts.len() >= 8);
    let mut types: BTreeSet<String> = BTreeSet::new();
    for frame in &session.texts {
        let kind = frame["type"].as_str().unwrap_or_else(|| panic!("a frame without a type: {frame}")).to_string();
        let allowed = allowed_fields(&m, &kind);
        assert!(!allowed.is_empty(), "the node sent a frame the manifest does not list: {kind}: {frame}");
        let produced = key_paths(frame, &map_paths(&allowed));
        let extra: Vec<_> = produced.difference(&allowed).collect();
        assert!(extra.is_empty(), "{kind} carries fields the manifest does not list: {extra:?} in {frame}");
        types.insert(kind);
    }
    for expected in ["ping", "pong", "node_stats", "node_profile", "log_line", "retrieve_response"] {
        assert!(types.contains(expected), "the session never sent {expected}");
    }
    // The refusal and the served answer both occurred, and the emptied forms.
    let errors: BTreeSet<_> =
        session.texts.iter().filter(|f| f["type"] == "retrieve_response").map(|f| f["error"].to_string()).collect();
    assert!(errors.contains("null") && errors.contains("\"grant_rejected\""));
    assert!(session.texts.iter().any(|f| f["type"] == "node_stats" && f["bands"] == json!([])));
    assert!(session.texts.iter().any(|f| f["type"] == "node_profile" && f["bands"] == json!([])));
    // The routing key made a v3 profile, filters keyed with its id (not the key).
    let v3 = session
        .texts
        .iter()
        .find(|f| f["type"] == "node_profile" && f["v"] == 3 && f["bands"][0]["terms"].is_object())
        .expect("a v3 profile");
    assert_eq!(v3["bands"][0]["terms"]["key_id"], "k1");
    assert_eq!(v3["bands"][0]["centroids"][0]["n"], 20);
    assert!(manifest_inbound_names(&m).contains("routing_key"));
    // The key is in no frame the node sent, in any common encoding (text, hex, std base64, raw
    // bytes as a JSON array), and so in no log_line; nor is the inbound frame echoed.
    let key_bytes: Vec<u8> = (0u8..32).collect();
    let hex: String = key_bytes.iter().map(|b| format!("{b:02x}")).collect();
    let std_b64 = ROUTING_KEY.replace('-', "+").replace('_', "/");
    let array = key_bytes.iter().map(u8::to_string).collect::<Vec<_>>().join(",");
    for frame in &session.texts {
        let text = frame.to_string();
        for needle in [ROUTING_KEY, hex.as_str(), std_b64.as_str(), array.as_str(), "routing_key"] {
            assert!(
                !text.contains(needle),
                "a sent {} frame contains the routing key ({needle}): {text}",
                frame["type"]
            );
        }
    }
    assert!(session.texts.iter().filter(|f| f["type"] == "log_line").count() >= 2);
}

fn manifest_inbound_names(m: &Value) -> BTreeSet<String> {
    m["inbound_secrets"].as_array().unwrap().iter().map(|e| e["name"].as_str().unwrap().to_string()).collect()
}

// --------------------------------------------------------------------------------------
// (c) The HTTP calls
// --------------------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct Seen {
    method: String,
    path: String,
    authorization: Option<String>,
    body: Option<Value>,
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// A tiny HTTP/1.1 server: records every request and answers 200 with a JSON body fitting it.
async fn http_server() -> (String, Arc<Mutex<Vec<Seen>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let log = Arc::new(Mutex::new(Vec::new()));
    let log2 = log.clone();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let log = log2.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                let head_end = loop {
                    let n = stream.read(&mut tmp).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if let Some(p) = find(&buf, b"\r\n\r\n") {
                        break p + 4;
                    }
                };
                let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
                let mut lines = head.split("\r\n");
                let mut request_line = lines.next().unwrap().split_whitespace();
                let (method, path) =
                    (request_line.next().unwrap().to_string(), request_line.next().unwrap().to_string());
                let (mut length, mut authorization) = (0usize, None);
                for line in lines {
                    let Some((k, v)) = line.split_once(':') else { continue };
                    match k.trim().to_ascii_lowercase().as_str() {
                        "content-length" => length = v.trim().parse().unwrap(),
                        "authorization" => authorization = Some(v.trim().to_string()),
                        _ => {}
                    }
                }
                while buf.len() < head_end + length {
                    let n = stream.read(&mut tmp).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                }
                let body =
                    (length > 0).then(|| serde_json::from_slice::<Value>(&buf[head_end..head_end + length]).unwrap());
                let answer = match path.as_str() {
                    "/aligner/classifications/version" => json!({"version": 7}),
                    "/aligner/classifications" => json!({"entries": [], "version": 7}),
                    p if p.starts_with("/.well-known/swarm-grant-keys") => json!({"keys": []}),
                    _ => json!({}),
                }
                .to_string();
                log.lock().unwrap().push(Seen { method, path, authorization, body });
                let response = format!("HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{answer}", answer.len());
                let _ = stream.write_all(response.as_bytes()).await;
                let _ = stream.shutdown().await;
            });
        }
    });
    (url, log)
}

/// Rules that match no file, and a retag that failed half way: a fully populated status.
struct Target;

impl RulesTarget for Target {
    fn current(&self) -> Manifest {
        Manifest::default()
    }
    fn replace(&self, _: &Manifest) {}
    fn on_applied(&self, _: &Manifest, _: &Manifest) -> bool {
        false
    }
    fn retag_active(&self) -> bool {
        false
    }
    fn unmatched(&self) -> Option<Vec<String>> {
        Some(vec!["/data/never-matched.txt".into()])
    }
    fn retag_progress(&self) -> Option<RetagProgress> {
        Some(RetagProgress { in_progress: true, done: 1, total: 2, failed: true })
    }
}

/// The manifest's HTTP entries, `METHOD /path` -> entry.
fn http_entries(m: &Value) -> Vec<(String, Value)> {
    all_entries(m)
        .into_iter()
        // The agent's and the Drive sync's calls are proved in their own crates.
        .filter(|e| {
            e["channel"] == "http"
                && e["id"].as_str().is_some_and(|id| !id.starts_with("agent_") && !id.starts_with("gdrive_"))
        })
        .map(|e| {
            let name = e["name"].as_str().unwrap();
            let name = if name.starts_with("GET") || name.starts_with("POST") {
                name.to_string()
            } else {
                panic!("an HTTP entry named {name}")
            };
            (name.replace("{org_id}", ORG), e)
        })
        .collect()
}

#[tokio::test]
async fn the_http_calls_are_the_manifests() {
    let m = manifest();
    let (url, log) = http_server().await;
    let key = Arc::new(DeviceKey::from_seed(&DEVICE_SEED, NODE, ORG).unwrap());
    let clock = SystemClock::shared();

    // Grant key sets.
    let keys = HttpKeySets::new(&url, ORG).unwrap();
    keys.platform().await.unwrap();
    keys.workspace().expect("a workspace set").await.unwrap();

    // Classification calls.
    let api = HttpClassifications::new(&url, key.clone(), clock.clone()).unwrap();
    assert_eq!(api.fetch_version().await, Some(7));
    api.fetch().await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let sync = ClassificationSync::new(
        dir.path().to_path_buf(),
        Arc::new(Target),
        Arc::new(HttpClassifications::new(&url, key, clock).unwrap()),
        SystemClock::shared(),
    );
    assert!(sync.report_unmatched(true).await, "the status was sent");

    let seen = log.lock().unwrap().clone();
    let entries = http_entries(&m);
    // Both ways: every call made is listed, every listed node-side relay call was made.
    let made: BTreeSet<String> = seen.iter().map(|s| format!("{} {}", s.method, s.path)).collect();
    let listed: BTreeSet<String> = entries.iter().map(|(n, _)| n.clone()).collect();
    assert_eq!(made, listed, "the HTTP calls made are the manifest's");

    for s in &seen {
        let (_, entry) = entries.iter().find(|(n, _)| *n == format!("{} {}", s.method, s.path)).unwrap();
        let fields = field_paths(entry);
        match (&s.authorization, entry["claims"].as_array()) {
            (Some(header), Some(claims)) => {
                let token = header.strip_prefix("Bearer ").expect("a bearer token");
                let got: BTreeSet<String> =
                    verified_connect_claims(token).as_object().unwrap().keys().cloned().collect();
                let want: BTreeSet<String> = claims.iter().map(|c| c.as_str().unwrap().to_string()).collect();
                assert_eq!(got, want, "token claims of {}", entry["name"]);
                assert_eq!(verified_connect_claims(token)["aud"], "swarm-node-api");
                assert!(fields.contains("header:Authorization"));
            }
            (None, None) => assert!(!fields.contains("header:Authorization")),
            other => panic!("{} {}: the token and the manifest disagree: {other:?}", s.method, s.path),
        }
        let body_fields: BTreeSet<String> =
            fields.iter().filter(|f| !f.starts_with("header:") && !f.starts_with("path:")).cloned().collect();
        match &s.body {
            Some(body) => {
                assert_same(&format!("{} {}", s.method, s.path), &key_paths(body, &BTreeSet::new()), &body_fields)
            }
            None => {
                assert!(body_fields.is_empty(), "{} {}: the manifest lists a body that is not sent", s.method, s.path)
            }
        }
    }
    // The key sets are asked for with nothing from the node but the workspace id in the path.
    assert!(seen
        .iter()
        .filter(|s| s.path.starts_with("/.well-known"))
        .all(|s| s.authorization.is_none() && s.body.is_none()));
}

// --------------------------------------------------------------------------------------
// Source scan: a new frame tag or HTTP caller must be added to the manifest
// --------------------------------------------------------------------------------------

fn rust_files(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") && path.file_name().is_some_and(|n| n != "tests.rs") {
            out.push(path);
        }
    }
}

#[test]
fn relay_source_has_no_unlisted_frame_or_http_caller() {
    let m = manifest();
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let frames = std::fs::read_to_string(src.join("frames.rs")).unwrap();
    let inbound = ["node_config", "manifest_version", "retrieve"];
    let listed: BTreeSet<String> =
        all_entries(&m).iter().filter(|e| is_text_frame(e)).map(|e| e["name"].as_str().unwrap().to_string()).collect();
    let mut tags = BTreeSet::new();
    for line in frames.lines().filter(|l| l.trim_start().starts_with("tag!(")) {
        let name = line.split('"').nth(1).unwrap_or_else(|| panic!("a tag line: {line}"));
        tags.insert(name.to_string());
        assert!(
            inbound.contains(&name) || listed.contains(name),
            "frames.rs declares the frame type {name}, which is neither inbound nor in the manifest"
        );
    }
    assert!(tags.len() >= 6, "the scan found the tags");
    // The log_line frame has no tag!(): it is a struct with a fixed type string.
    assert!(frames.contains(r#"kind: "log_line""#) && listed.contains("log_line"));

    // The routing module's frame tags (hand-written, not tag!()): outbound ones are listed,
    // inbound ones are in the manifest's inbound section, and none is both.
    let routing = std::fs::read_to_string(src.join("routing.rs")).unwrap();
    let inbound_listed = manifest_inbound_names(&m);
    let routing_tags: BTreeSet<String> = routing
        .lines()
        .filter(|l| l.trim_start().starts_with("const NAME: &'static str"))
        .map(|l| l.split('"').nth(1).unwrap_or_else(|| panic!("a tag line: {l}")).to_string())
        .collect();
    assert!(routing_tags.contains("routing_key"), "the scan found the routing tags");
    for name in &routing_tags {
        assert!(inbound_listed.contains(name) || listed.contains(name), "routing.rs declares the frame type {name}, which is in neither the manifest's frames nor its inbound_secrets");
    }
    assert!(inbound_listed.is_disjoint(&listed), "an inbound frame is also listed as one the node sends");

    // Only these two files make HTTP calls; each is covered by manifest entries.
    let mut files = Vec::new();
    rust_files(&src, &mut files);
    let callers: BTreeSet<String> = files
        .iter()
        .filter(|p| std::fs::read_to_string(p).unwrap().contains("reqwest::"))
        .map(|p| p.file_name().unwrap().to_string_lossy().to_string())
        .collect();
    assert_eq!(
        callers,
        BTreeSet::from(["classifications.rs".to_string(), "grants.rs".to_string()]),
        "a new HTTP caller needs a manifest entry and an edit here"
    );
    // Nothing else opens a socket or a WebSocket.
    let connectors: BTreeSet<String> = files
        .iter()
        .filter(|p| {
            let t = std::fs::read_to_string(p).unwrap();
            t.contains("connect_async") || t.contains("TcpStream::connect") || t.contains("UdpSocket")
        })
        .map(|p| p.file_name().unwrap().to_string_lossy().to_string())
        .collect();
    assert_eq!(connectors, BTreeSet::from(["client.rs".to_string()]));
}
