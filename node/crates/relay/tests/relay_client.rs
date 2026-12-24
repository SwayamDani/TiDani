//! The relay client against an in-process fake server: connect, retrieve, heartbeats,
//! reconnect, revocation, clock refusals, deadlines, busy, controls, cancellation.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::result_large_err, missing_docs)]

mod common;

use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::*;
use futures_util::{SinkExt, StreamExt};
use relay::client::{RunOutcome, Timing, EXIT_ACCESS_REVOKED};
use relay::frames::RefusalReason;
use relay::retrieval::{AccessOutcome, RetrievalPool, DEFAULT_QUEUE, DEFAULT_WORKERS};
use serde_json::{json, Value};
use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::WebSocketStream;

const RID: &str = "9a8b7c6d-5e4f-4a3b-8c2d-1e0f9a8b7c6d";
const RID2: &str = "1a8b7c6d-5e4f-4a3b-8c2d-1e0f9a8b7c6d";
const WAIT: Duration = Duration::from_secs(5);

/// How the fake server answers one handshake.
#[derive(Clone)]
enum Answer {
    Accept,
    Status(u16, Option<String>),
}

struct Conn {
    ws: WebSocketStream<TcpStream>,
    token: String,
}

impl Conn {
    async fn send(&mut self, text: String) {
        self.ws.send(Message::text(text)).await.unwrap();
    }

    /// The next JSON frame, skipping control messages.
    async fn next_json(&mut self) -> Option<Value> {
        loop {
            match tokio::time::timeout(WAIT, self.ws.next()).await.ok()?? {
                Ok(Message::Text(t)) => return serde_json::from_str(&t).ok(),
                Ok(Message::Close(_)) | Err(_) => return None,
                Ok(_) => continue,
            }
        }
    }

    /// The next frame of `kind`, skipping others.
    async fn expect(&mut self, kind: &str) -> Value {
        let deadline = std::time::Instant::now() + WAIT;
        loop {
            assert!(std::time::Instant::now() < deadline, "no {kind} frame in time");
            let frame = self.next_json().await.unwrap_or_else(|| panic!("connection ended waiting for {kind}"));
            if std::env::var_os("RELAY_TEST_TRACE").is_some() {
                eprintln!("frame: {frame}");
            }
            if frame["type"] == kind {
                return frame;
            }
        }
    }

    /// The close code the client sends, reading until it comes.
    async fn close_code(&mut self) -> Option<u16> {
        loop {
            match tokio::time::timeout(WAIT, self.ws.next()).await.ok()?? {
                Ok(Message::Close(frame)) => return frame.map(|f| u16::from(f.code)),
                Ok(_) => continue,
                Err(_) => return None,
            }
        }
    }

    async fn close_with(&mut self, code: u16, reason: &str) {
        let _ =
            self.ws.close(Some(CloseFrame { code: CloseCode::from(code), reason: reason.to_string().into() })).await;
    }
}

struct FakeServer {
    url: String,
    conns: mpsc::Receiver<Conn>,
    attempts: Arc<AtomicUsize>,
}

impl FakeServer {
    async fn start(plan: Vec<Answer>) -> FakeServer {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let (tx, conns) = mpsc::channel(16);
        let attempts = Arc::new(AtomicUsize::new(0));
        let plan = Arc::new(Mutex::new(VecDeque::from(plan)));
        let counter = attempts.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                counter.fetch_add(1, Ordering::SeqCst);
                let answer = plan.lock().unwrap().pop_front().unwrap_or(Answer::Accept);
                let tx = tx.clone();
                tokio::spawn(async move {
                    let token = Arc::new(Mutex::new(String::new()));
                    let seen = token.clone();
                    let callback = move |req: &Request, mut resp: Response| -> Result<Response, ErrorResponse> {
                        assert_eq!(req.uri().path(), "/relay/aligner");
                        assert!(req.uri().query().is_none(), "no credential in the URL");
                        let offered =
                            req.headers().get("Sec-WebSocket-Protocol").unwrap().to_str().unwrap().to_string();
                        *seen.lock().unwrap() = offered.clone();
                        match answer {
                            Answer::Accept => {
                                resp.headers_mut().insert("Sec-WebSocket-Protocol", offered.parse().unwrap());
                                Ok(resp)
                            }
                            Answer::Status(code, body) => {
                                let mut r = ErrorResponse::new(body);
                                *r.status_mut() = code.try_into().unwrap();
                                Err(r)
                            }
                        }
                    };
                    if let Ok(ws) = tokio_tungstenite::accept_hdr_async(stream, callback).await {
                        let token = token.lock().unwrap().clone();
                        let _ = tx.send(Conn { ws, token }).await;
                    }
                });
            }
        });
        FakeServer { url, conns, attempts }
    }

    async fn conn(&mut self) -> Conn {
        tokio::time::timeout(WAIT, self.conns.recv()).await.expect("the client connects").unwrap()
    }
}

fn pool() -> RetrievalPool {
    RetrievalPool::new(DEFAULT_WORKERS, DEFAULT_QUEUE, Duration::from_secs(5)).unwrap()
}

#[tokio::test]
async fn connect_config_retrieve_results() {
    let mut server = FakeServer::start(vec![]).await;
    let w = wire(&server.url, pool(), fast_timing(), false);
    let client = w.client.clone();
    let run = tokio::spawn(async move { client.run().await });
    let mut conn = server.conn().await;

    let claims = verified_connect_claims(&conn.token);
    assert_eq!(
        (claims["aud"].as_str(), claims["sub"].as_str(), claims["org"].as_str()),
        (Some("swarm-relay-aligner"), Some(NODE), Some(ORG))
    );
    assert_eq!(claims["exp"].as_i64().unwrap() - claims["iat"].as_i64().unwrap(), 60);

    // Before node_config: nothing is served.
    conn.send(retrieve_frame(RID, "M", "early")).await;
    let early = conn.expect("retrieve_response").await;
    assert_eq!((early["ok"].as_bool(), early["error"].as_str()), (Some(false), Some("not_configured")));

    conn.send(node_config("B")).await;
    conn.send(json!({"type": "manifest_version", "v": 2, "version": 0}).to_string()).await;
    conn.send(retrieve_frame(RID, "M", "revenue")).await;
    let answer = conn.expect("retrieve_response").await;
    assert_eq!(answer["v"], 2);
    assert_eq!(answer["request_id"], RID);
    assert_eq!(answer["ok"], true);
    assert_eq!(answer["error"], Value::Null);
    assert_eq!(answer["results"][0]["text"], "answer to revenue");
    assert_eq!(answer["source_names"], json!([]));

    // A grant below the floor; then the server's ping.
    conn.send(retrieve_frame(RID2, "A", "q")).await;
    assert_eq!(conn.expect("retrieve_response").await["error"], "grant_rejected");
    conn.send(r#"{"type": "ping"}"#.into()).await;
    conn.expect("pong").await;
    // The node's own presence ping.
    conn.expect("ping").await;
    // Unknown frames and garbage are ignored; the connection stays up.
    conn.send(r#"{"type": "something_new", "x": 1}"#.into()).await;
    conn.send("not json".into()).await;
    conn.send(r#"{"type": "ping"}"#.into()).await;
    conn.expect("pong").await;

    let records = w.access.0.lock().unwrap().clone();
    assert_eq!(records.len(), 3);
    assert_eq!(records[1].grant_id.as_deref(), Some("grant-1"));
    assert_eq!(records[1].outcome, AccessOutcome::Served);
    assert_eq!(records[1].result_count, 1);
    assert_eq!(records[2].outcome, AccessOutcome::Refused(RefusalReason::GrantRejected));

    w.client.stop();
    assert_eq!(conn.close_code().await, Some(1000), "an orderly goodbye");
    assert_eq!(run.await.unwrap(), RunOutcome::Stopped);
}

#[tokio::test]
async fn each_connect_sends_a_fresh_token_and_a_drop_reconnects() {
    let mut server = FakeServer::start(vec![]).await;
    let w = wire(&server.url, pool(), fast_timing(), false);
    let client = w.client.clone();
    let run = tokio::spawn(async move { client.run().await });
    let mut first = server.conn().await;
    first.close_with(1001, "going away").await;
    let mut second = server.conn().await;
    assert_ne!(first.token, second.token);
    drop(second.ws.get_mut().shutdown().await);
    drop(second);
    let third = server.conn().await;
    assert!(w.client.is_connected() || server.attempts.load(Ordering::SeqCst) >= 3);
    drop(third);
    w.client.stop();
    assert_eq!(tokio::time::timeout(WAIT, run).await.unwrap().unwrap(), RunOutcome::Stopped);
}

#[tokio::test]
async fn accepted_then_dropped_connections_back_off_ever_longer() {
    let mut server = FakeServer::start(vec![]).await;
    let w = wire(&server.url, pool(), fast_timing(), false);
    let client = w.client.clone();
    let run = tokio::spawn(async move { client.run().await });
    for expected in 1..=4u32 {
        let mut conn = server.conn().await;
        conn.close_with(1001, "going away").await;
        drop(conn);
        for _ in 0..200 {
            if w.client.backoff_attempt() >= expected {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(w.client.backoff_attempt(), expected, "a drop right after the connect does not reset the backoff");
    }
    w.client.stop();
    assert_eq!(tokio::time::timeout(WAIT, run).await.unwrap().unwrap(), RunOutcome::Stopped);
}

#[tokio::test]
async fn a_connection_that_stayed_up_resets_the_backoff() {
    let mut server = FakeServer::start(vec![]).await;
    let timing = Timing { healthy_after: Duration::from_millis(300), ..fast_timing() };
    let w = wire(&server.url, pool(), timing, false);
    let client = w.client.clone();
    let run = tokio::spawn(async move { client.run().await });
    // Two quick drops: the backoff has grown.
    for expected in 1..=2u32 {
        let mut conn = server.conn().await;
        conn.close_with(1001, "going away").await;
        drop(conn);
        for _ in 0..200 {
            if w.client.backoff_attempt() >= expected {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(w.client.backoff_attempt(), expected);
    }
    // A healthy one that then ends: back to 0, and the next wait is the first again (1 after it).
    let mut conn = server.conn().await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    conn.close_with(1001, "going away").await;
    drop(conn);
    for _ in 0..200 {
        if w.client.backoff_attempt() == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(w.client.backoff_attempt(), 1, "reset to 0 by the healthy connection, then this reconnect counts once");
    w.client.stop();
    assert_eq!(tokio::time::timeout(WAIT, run).await.unwrap().unwrap(), RunOutcome::Stopped);
}

#[tokio::test]
async fn refused_handshakes_401_and_403_are_revocations() {
    for status in [401, 403] {
        let server = FakeServer::start(vec![Answer::Status(status, None)]).await;
        let w = wire(&server.url, pool(), fast_timing(), false);
        let outcome = tokio::time::timeout(WAIT, w.client.run()).await.unwrap();
        assert!(matches!(outcome, RunOutcome::AccessRevoked(ref r) if r.contains(&status.to_string())), "{outcome:?}");
        assert_eq!(server.attempts.load(Ordering::SeqCst), 1, "no retry");
    }
    assert_eq!(EXIT_ACCESS_REVOKED, 77);
}

#[tokio::test]
async fn a_revoking_close_on_a_live_connection_ends_the_relay() {
    for code in [4001u16, 4003] {
        let mut server = FakeServer::start(vec![]).await;
        let w = wire(&server.url, pool(), fast_timing(), false);
        let client = w.client.clone();
        let run = tokio::spawn(async move { client.run().await });
        let mut conn = server.conn().await;
        conn.close_with(code, "Node removed").await;
        let outcome = tokio::time::timeout(WAIT, run).await.unwrap().unwrap();
        assert_eq!(outcome, RunOutcome::AccessRevoked(format!("closed by the server with {code}: Node removed")));
    }
}

#[tokio::test]
async fn ordinary_failures_keep_reconnecting_until_a_revocation() {
    let server = FakeServer::start(vec![
        Answer::Status(500, None),
        Answer::Status(400, Some("not json".into())),
        Answer::Status(503, None),
        Answer::Status(403, None),
    ])
    .await;
    let w = wire(&server.url, pool(), fast_timing(), false);
    let outcome = tokio::time::timeout(WAIT, w.client.run()).await.unwrap();
    assert!(matches!(outcome, RunOutcome::AccessRevoked(_)));
    assert_eq!(server.attempts.load(Ordering::SeqCst), 4);
    assert!(w.client.problem().is_none(), "a 400 without the clock code is an ordinary failure");
}

#[tokio::test]
async fn a_clock_refusal_keeps_retrying_and_reports_the_problem() {
    let body = json!({"code": "clock_skew", "detail": "This computer's clock is 10 minutes behind.", "skew_seconds": -600, "server_time": 1});
    let mut server = FakeServer::start(vec![
        Answer::Status(400, Some(body.to_string())),
        Answer::Status(400, Some(body.to_string())),
    ])
    .await;
    let w = wire(&server.url, pool(), fast_timing(), false);
    let client = w.client.clone();
    let run = tokio::spawn(async move { client.run().await });
    let mut conn = server.conn().await;
    assert_eq!(server.attempts.load(Ordering::SeqCst), 3);
    // Cleared once a connect succeeded.
    for _ in 0..100 {
        if w.client.problem().is_none() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(w.client.problem().is_none());

    // A 4011 close is a clock problem too, not a revocation.
    conn.close_with(4011, "clock").await;
    let _again = server.conn().await;
    w.client.stop();
    assert_eq!(tokio::time::timeout(WAIT, run).await.unwrap().unwrap(), RunOutcome::Stopped);
}

#[tokio::test]
async fn a_4011_close_sets_the_problem_while_retrying() {
    // After the first connect, the server is unreachable: the problem stays visible.
    let mut plan = vec![Answer::Accept];
    plan.extend((0..1000).map(|_| Answer::Status(503, None)));
    let mut server = FakeServer::start(plan).await;
    let w = wire(&server.url, pool(), fast_timing(), false);
    let client = w.client.clone();
    let run = tokio::spawn(async move { client.run().await });
    let mut conn = server.conn().await;
    conn.close_with(4011, "clock").await;
    for _ in 0..200 {
        if w.client.problem().is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let problem = w.client.problem().expect("the clock problem is reported");
    assert_eq!(problem["code"], "clock_skew");
    w.client.stop();
    let _ = tokio::time::timeout(WAIT, run).await;
}

#[tokio::test]
async fn a_retrieval_past_its_deadline_is_a_node_error_and_a_full_node_is_busy() {
    let mut server = FakeServer::start(vec![]).await;
    let w = wire(&server.url, RetrievalPool::new(1, 0, Duration::from_millis(300)).unwrap(), fast_timing(), false);
    *w.handler.delay.lock().unwrap() = Duration::from_secs(2);
    let client = w.client.clone();
    let run = tokio::spawn(async move { client.run().await });
    let mut conn = server.conn().await;
    conn.send(node_config("A")).await;
    let started = std::time::Instant::now();
    conn.send(retrieve_frame(RID, "M", "slow")).await;
    conn.send(retrieve_frame(RID2, "M", "second")).await;
    let mut answers = [conn.expect("retrieve_response").await, conn.expect("retrieve_response").await];
    answers.sort_by_key(|a| a["request_id"].as_str().unwrap().to_string());
    let (second, first) = (&answers[0], &answers[1]);
    assert_eq!((second["request_id"].as_str(), second["error"].as_str()), (Some(RID2), Some("busy")));
    assert_eq!((first["request_id"].as_str(), first["error"].as_str()), (Some(RID), Some("node_error")));
    let elapsed = started.elapsed();
    assert!(elapsed >= Duration::from_millis(250) && elapsed < Duration::from_millis(1500), "{elapsed:?}");
    for _ in 0..100 {
        if w.handler.cancelled_seen.load(Ordering::SeqCst) == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(w.handler.cancelled_seen.load(Ordering::SeqCst), 1, "the handler was told to stop");
    w.client.stop();
    let _ = tokio::time::timeout(WAIT, run).await;
}

#[tokio::test]
async fn a_dropped_connection_cancels_its_retrievals() {
    let mut server = FakeServer::start(vec![]).await;
    let w = wire(&server.url, pool(), fast_timing(), false);
    *w.handler.delay.lock().unwrap() = Duration::from_secs(3);
    let client = w.client.clone();
    let run = tokio::spawn(async move { client.run().await });
    let mut conn = server.conn().await;
    conn.send(node_config("A")).await;
    conn.send(retrieve_frame(RID, "M", "slow")).await;
    while w.handler.calls.load(Ordering::SeqCst) == 0 {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    conn.close_with(1001, "deploy").await;
    for _ in 0..200 {
        if w.handler.cancelled_seen.load(Ordering::SeqCst) == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(w.handler.cancelled_seen.load(Ordering::SeqCst), 1);
    w.client.stop();
    let _ = tokio::time::timeout(WAIT, run).await;
}

#[tokio::test]
async fn restart_cycles_the_connection_and_deregister_and_full_restart_end_it() {
    let mut server = FakeServer::start(vec![]).await;
    let w = wire(&server.url, pool(), fast_timing(), false);
    let client = w.client.clone();
    let run = tokio::spawn(async move { client.run().await });
    let mut conn = server.conn().await;
    conn.send(r#"{"type": "restart"}"#.into()).await;
    assert_eq!(conn.close_code().await, Some(1000));
    let mut conn = server.conn().await;
    conn.send(r#"{"type": "deregister"}"#.into()).await;
    assert_eq!(conn.close_code().await, Some(1000));
    assert_eq!(tokio::time::timeout(WAIT, run).await.unwrap().unwrap(), RunOutcome::Deregistered);

    let w = wire(&server.url, pool(), fast_timing(), false);
    let client = w.client.clone();
    let run = tokio::spawn(async move { client.run().await });
    let mut conn = server.conn().await;
    conn.send(r#"{"type": "full_restart"}"#.into()).await;
    assert_eq!(conn.close_code().await, Some(1000));
    assert_eq!(tokio::time::timeout(WAIT, run).await.unwrap().unwrap(), RunOutcome::FullRestart);
}

#[tokio::test]
async fn an_unanswered_keepalive_ping_ends_the_connection() {
    let mut server = FakeServer::start(vec![]).await;
    let mut timing = fast_timing();
    timing.ws_ping_interval = Duration::from_millis(100);
    timing.ws_ping_timeout = Duration::from_millis(150);
    let w = wire(&server.url, pool(), timing, false);
    let client = w.client.clone();
    let run = tokio::spawn(async move { client.run().await });
    // The server never reads, so it never answers the ping.
    let silent = server.conn().await;
    let next = server.conn().await;
    drop((silent, next));
    w.client.stop();
    let _ = tokio::time::timeout(WAIT, run).await;
}

#[tokio::test]
async fn an_answered_keepalive_keeps_the_connection() {
    let mut server = FakeServer::start(vec![]).await;
    let mut timing = fast_timing();
    timing.ws_ping_interval = Duration::from_millis(50);
    timing.ws_ping_timeout = Duration::from_millis(100);
    let w = wire(&server.url, pool(), timing, false);
    let client = w.client.clone();
    let run = tokio::spawn(async move { client.run().await });
    let mut conn = server.conn().await;
    // Reading answers pings; a second ping frame after 600 ms means the socket is the same one.
    let deadline = std::time::Instant::now() + Duration::from_millis(600);
    while std::time::Instant::now() < deadline {
        let _ = tokio::time::timeout(Duration::from_millis(50), conn.ws.next()).await;
    }
    assert_eq!(server.attempts.load(Ordering::SeqCst), 1);
    w.client.stop();
    let _ = tokio::time::timeout(WAIT, run).await;
}

#[tokio::test]
async fn stats_and_profile_are_sent_on_connect_and_the_owner_can_turn_them_off() {
    let mut server = FakeServer::start(vec![]).await;
    let w = wire(&server.url, pool(), fast_timing(), true);
    let client = w.client.clone();
    let run = tokio::spawn(async move { client.run().await });
    let mut conn = server.conn().await;
    // The two loops are independent: either frame may come first.
    let (mut stats, mut profile) = (Value::Null, Value::Null);
    while stats.is_null() || profile.is_null() {
        let frame = conn.next_json().await.expect("frames on connect");
        match frame["type"].as_str() {
            Some("node_stats") => stats = frame,
            Some("node_profile") => profile = frame,
            _ => {}
        }
    }
    assert_eq!(stats, json!({"v": 2, "type": "node_stats", "bands": [{"lo": "A", "hi": "B", "files": {".md": 3}}]}));
    assert_eq!(profile["model"], "test-model");

    // Unchanged frames are not sent again; turning stats off sends the empty frame once.
    w.controls.set_stats(false);
    let off = conn.expect("node_stats").await;
    assert_eq!(off["bands"], json!([]));
    w.controls.set_profile(false);
    let off = conn.expect("node_profile").await;
    assert_eq!((off["bands"].clone(), off["dimension"].clone()), (json!([]), json!(4)));
    // Nothing more while off: only pings for a few intervals.
    let deadline = std::time::Instant::now() + Duration::from_millis(700);
    while std::time::Instant::now() < deadline {
        if let Ok(Some(frame)) = tokio::time::timeout(Duration::from_millis(100), conn.next_json()).await {
            assert_eq!(frame["type"], "ping", "nothing but pings while the frames are off: {frame}");
        }
    }
    w.controls.set_stats(true);
    assert_eq!(conn.expect("node_stats").await, stats);
    w.client.stop();
    let _ = tokio::time::timeout(WAIT, run).await;
}

const ROUTING_KEY: &str = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8";

fn routing_key_frame(key_id: &str) -> String {
    json!({"type": "routing_key", "v": 2, "key_id": key_id, "key": ROUTING_KEY, "profile_version": 3}).to_string()
}

/// Reads frames until a `node_profile` arrives.
async fn profile_frame(conn: &mut Conn) -> Value {
    conn.expect("node_profile").await
}

#[tokio::test]
async fn a_routing_key_makes_the_profile_v3_and_a_connection_without_one_stays_v2() {
    let mut server = FakeServer::start(vec![]).await;
    let w = wire(&server.url, pool(), fast_timing(), true);
    let client = w.client.clone();
    let run = tokio::spawn(async move { client.run().await });
    let mut conn = server.conn().await;
    // Without a key: v2, exactly as before.
    let first = profile_frame(&mut conn).await;
    assert_eq!(first["v"], 2);
    assert!(first["bands"][0]["centroids"][0].is_string());
    // The key arrives: a v3 frame at once, built for that key.
    conn.send(node_config("A")).await;
    conn.send(routing_key_frame("k1")).await;
    let v3 = loop {
        let f = profile_frame(&mut conn).await;
        if f["v"] == 3 {
            break f;
        }
    };
    assert_eq!(v3["bands"][0]["centroids"][0], json!({"c": "AAAAAA", "n": 20}));
    assert_eq!(v3["bands"][0]["terms"]["key_id"], "k1");
    let last = w.source.requests.lock().unwrap().last().cloned().unwrap();
    let routing = last.routing.unwrap();
    assert_eq!((routing.key_id.as_str(), routing.profile_version, last.bloom), ("k1", 3, true));
    assert_eq!(routing.key[..4], [0, 1, 2, 3]);
    // A rotated key replaces it.
    conn.send(routing_key_frame("k2")).await;
    let rotated = loop {
        let f = profile_frame(&mut conn).await;
        if f["bands"][0]["terms"]["key_id"] == "k2" {
            break f;
        }
    };
    assert_eq!(rotated["v"], 3);
    // An invalid routing_key is ignored: the key stays.
    conn.send(json!({"type": "routing_key", "key_id": "bad", "key": "short", "profile_version": 3}).to_string()).await;
    conn.send(json!({"type": "routing_key", "key_id": "k3", "key": ROUTING_KEY, "profile_version": 2}).to_string())
        .await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(w.source.requests.lock().unwrap().last().unwrap().routing.as_ref().unwrap().key_id, "k2");
    drop(conn);

    // Reconnect to a server that sends no routing_key: v2 again, routing is per connection.
    let mut conn = server.conn().await;
    let again = profile_frame(&mut conn).await;
    assert_eq!(again["v"], 2);
    assert!(w.source.requests.lock().unwrap().last().unwrap().routing.is_none());
    w.client.stop();
    let _ = tokio::time::timeout(WAIT, run).await;
}

#[tokio::test]
async fn the_bloom_switch_rebuilds_the_profile_at_once_and_profile_off_sends_the_empty_v3() {
    let mut server = FakeServer::start(vec![]).await;
    let w = wire(&server.url, pool(), fast_timing(), true);
    let client = w.client.clone();
    let run = tokio::spawn(async move { client.run().await });
    let mut conn = server.conn().await;
    conn.send(routing_key_frame("k1")).await;
    loop {
        let f = profile_frame(&mut conn).await;
        if f["v"] == 3 {
            assert!(f["bands"][0]["terms"].is_object());
            break;
        }
    }
    // Bloom off: the source is asked without it and a new frame follows, without filters.
    w.controls.set_bloom(false);
    let nofilters = profile_frame(&mut conn).await;
    assert_eq!(nofilters["v"], 3);
    assert!(nofilters["bands"][0]["terms"].is_null());
    assert!(!w.source.requests.lock().unwrap().last().unwrap().bloom);
    w.controls.set_bloom(true);
    assert!(profile_frame(&mut conn).await["bands"][0]["terms"].is_object());
    // Profile off with a routing key: the empty v3 frame.
    w.controls.set_profile(false);
    let empty = profile_frame(&mut conn).await;
    assert_eq!(empty, json!({"v": 3, "type": "node_profile", "model": "test-model", "dimension": 4, "bands": []}));
    w.client.stop();
    let _ = tokio::time::timeout(WAIT, run).await;
}

#[tokio::test]
async fn profile_off_without_a_routing_key_sends_the_empty_v2() {
    let mut server = FakeServer::start(vec![]).await;
    let w = wire(&server.url, pool(), fast_timing(), true);
    w.controls.set_profile(false);
    let client = w.client.clone();
    let run = tokio::spawn(async move { client.run().await });
    let mut conn = server.conn().await;
    let empty = profile_frame(&mut conn).await;
    assert_eq!(empty, json!({"v": 2, "type": "node_profile", "model": "test-model", "dimension": 4, "bands": []}));
    w.client.stop();
    let _ = tokio::time::timeout(WAIT, run).await;
}

#[tokio::test]
async fn log_lines_flow_only_while_watched() {
    let mut server = FakeServer::start(vec![]).await;
    let w = wire(&server.url, pool(), fast_timing(), false);
    // Off by default (RFC 0002 §10; unit tests in client.rs cover that): the owner allows it here.
    w.controls.set_log_watch(true);
    w.logs.record("before".into(), 1.0);
    let client = w.client.clone();
    let run = tokio::spawn(async move { client.run().await });
    let mut conn = server.conn().await;
    conn.send(r#"{"type": "watch_start"}"#.into()).await;
    let line = conn.expect("log_line").await;
    assert_eq!(line, json!({"type": "log_line", "line": "before", "ts": 1.0}), "the backlog comes first");
    w.logs.record_ready(2.0);
    assert_eq!(conn.expect("log_line").await["phase"], "ready");
    conn.send(r#"{"type": "watch_stop"}"#.into()).await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    w.logs.record("unwatched".into(), 3.0);
    let deadline = std::time::Instant::now() + Duration::from_millis(300);
    while std::time::Instant::now() < deadline {
        if let Ok(Some(frame)) = tokio::time::timeout(Duration::from_millis(100), conn.next_json()).await {
            assert_ne!(frame["type"], "log_line");
        }
    }
    w.client.stop();
    let _ = tokio::time::timeout(WAIT, run).await;
}

#[tokio::test]
async fn without_a_device_key_there_is_nothing_to_connect_with() {
    let server = FakeServer::start(vec![]).await;
    let w = wire(&server.url, pool(), fast_timing(), false);
    // Rebuild without a key: the public parts make that a revocation before any connect.
    let parts_client = {
        use relay::client::{RelayClient, RelayParts};
        use relay::clock::SystemClock;
        use relay::retrieval::{NoAccessLog, Responder};
        let responder =
            Arc::new(Responder::new(None, pool(), w.handler.clone(), Arc::new(NoAccessLog), SystemClock::shared()));
        RelayClient::new(RelayParts {
            server_url: server.url.clone(),
            node_name: "n".into(),
            device_key: None,
            responder,
            sync: None,
            profile: None,
            controls: Default::default(),
            logs: Default::default(),
            clock: SystemClock::shared(),
            timing: fast_timing(),
        })
    };
    let outcome = tokio::time::timeout(WAIT, parts_client.run()).await.unwrap();
    assert!(matches!(outcome, RunOutcome::AccessRevoked(ref r) if r.contains("no device key")));
    assert_eq!(server.attempts.load(Ordering::SeqCst), 0);
}
