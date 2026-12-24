//! The relay socket: the node's persistent outbound WebSocket to `/relay/aligner`
//! (`aligner/src/relay/client.py`, `AlignRelayClient`).
//!
//! * **Connect.** A fresh connect token, signed with the device key, as the WebSocket
//!   subprotocol (never in the URL). Without a device key the node has nothing to connect
//!   with: it stops as revoked, for the app to register it again.
//! * **Reconnect.** Full jitter: each wait is uniform over `[0, min(60, 2·2ⁿ))` after `n`
//!   failed attempts (the exponent capped at 16), and also after a close, so a fleet
//!   dropped by one deploy does not come back in lockstep. `n` grows with every connect that
//!   fails *and* with every connection that ends; it resets to 0 only once a connection has
//!   stayed up for [`Timing::healthy_after`] (30 s), so a server that accepts and then drops
//!   at once is met with growing waits, not a reconnect every 0-2 s.
//! * **Access revoked.** A handshake refused with HTTP 401 or 403, a close with 4001 or 4003,
//!   or no device key: retrying cannot succeed, so [`RelayClient::run`] returns
//!   [`RunOutcome::AccessRevoked`] and the process should exit with [`EXIT_ACCESS_REVOKED`].
//! * **Clock off.** A handshake refused with HTTP 400 and the `clock_skew` body, or a close
//!   with 4011: not a revocation. The server's answer is kept in [`RelayClient::problem`]
//!   for the app to show, and the node keeps retrying with backoff.
//! * **Heartbeats.** A WebSocket ping every 20 s; no pong within 15 s ends the connection.
//!   A `{"type":"ping"}` presence frame every 30 s, and `{"type":"pong"}` to the server's.
//! * **Goodbye.** [`RelayClient::stop`] closes with 1000 and waits at most 5 s for the close
//!   handshake. `restart` cycles the connection, `deregister` closes it for good,
//!   `full_restart` ends [`run`](RelayClient::run) with [`RunOutcome::FullRestart`].
//! * **Back-pressure.** Everything the node sends goes through one bounded queue to one
//!   writer; a full queue makes the senders wait. Retrievals are bounded by the
//!   [`RetrievalPool`](crate::retrieval::RetrievalPool) (busy past workers + queue), each
//!   has its time limit, and every retrieval still running when its connection ends is
//!   cancelled (its answer could not be delivered).
//! * **Frames.** Inbound messages larger than 1 MiB end the connection (the Python
//!   `websockets` default).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::protocol::{CloseFrame, WebSocketConfig};
use tokio_tungstenite::tungstenite::{Error as WsError, Message};

use crate::classifications::ClassificationSync;
use crate::clock::Clock;
use crate::connect::{DeviceKey, CONNECT_AUDIENCE};
use crate::egress::{frame_loop, EgressControls, Kind, ProfileSource, RoutingConfig};
use crate::frames::{Inbound, PING, PONG};
use crate::logs::LogBuffer;
use crate::retrieval::{CancelToken, Responder};

/// `watch_start`: obeyed only while the owner allows watching the log (RFC 0002 §10).
fn start_watching(controls: &EgressControls, logs: &LogBuffer) {
    if controls.get().log_watch {
        logs.set_watching(true);
    } else {
        tracing::info!("relay: watch_start ignored: the owner has not allowed log watching");
    }
}

/// Sends the buffer's new lines as `log_line` frames, every `every`, while watched. A watch
/// ends when the owner turns the setting off.
async fn forward_logs(out: mpsc::Sender<String>, logs: Arc<LogBuffer>, controls: EgressControls, every: Duration) {
    let mut next = 0u64;
    loop {
        tokio::time::sleep(every).await;
        if !controls.get().log_watch && logs.is_watching() {
            logs.set_watching(false);
        }
        if !logs.is_watching() {
            continue;
        }
        let (lines, upto) = logs.since(next);
        for line in lines {
            let Ok(text) = serde_json::to_string(&line) else { continue };
            if out.send(text).await.is_err() {
                return;
            }
        }
        next = upto;
    }
}

/// The process exit code for "the server revoked this node's access", read by the
/// supervisor (the agent, and the desktop app before it).
pub const EXIT_ACCESS_REVOKED: i32 = 77;

/// The relay's path on the server.
pub const RELAY_PATH: &str = "/relay/aligner";

const CLOCK_SKEW: &str = "clock_skew";
const CLOCK_DETAIL: &str =
    "This computer's clock is off. Set the date and time to update automatically, and Swarm will reconnect on its own.";
const MAX_MESSAGE_BYTES: usize = 1 << 20;

/// The client's timings. [`Default`] is the Python client's.
#[derive(Debug, Clone)]
pub struct Timing {
    /// WebSocket ping interval (20 s).
    pub ws_ping_interval: Duration,
    /// How long a WebSocket ping may go unanswered (15 s).
    pub ws_ping_timeout: Duration,
    /// The presence `ping` frame's interval (30 s).
    pub presence_ping: Duration,
    /// How long a close handshake may take (5 s).
    pub close_timeout: Duration,
    /// `node_stats` / `node_profile` recompute interval (60 s).
    pub frames_interval: Duration,
    /// How often the log forwarder looks for new lines while watched (0.3 s).
    pub log_poll: Duration,
    /// The first reconnect window (2 s).
    pub initial_backoff: f64,
    /// The largest reconnect window (60 s).
    pub max_backoff: f64,
    /// A connection that has stayed up this long was healthy: only then does the reconnect
    /// backoff reset (30 s: longer than the WebSocket ping interval of 20 s, so at least one
    /// ping/pong round trip has proved the peer alive, and than the 15 s a lost pong takes
    /// to notice; short enough that a normal drop after hours of service reconnects at once).
    pub healthy_after: Duration,
    /// Outbound frames queued before senders wait.
    pub outbound_queue: usize,
}

impl Default for Timing {
    fn default() -> Self {
        Timing {
            ws_ping_interval: Duration::from_secs(20),
            ws_ping_timeout: Duration::from_secs(15),
            presence_ping: Duration::from_secs(30),
            close_timeout: Duration::from_secs(5),
            frames_interval: crate::egress::STATS_INTERVAL,
            log_poll: Duration::from_millis(300),
            initial_backoff: 2.0,
            max_backoff: 60.0,
            healthy_after: Duration::from_secs(30),
            outbound_queue: 64,
        }
    }
}

/// Everything the client needs.
pub struct RelayParts {
    /// The server's base URL (`SWARM_SERVER_URL`), http(s) or ws(s).
    pub server_url: String,
    /// This node's registered name, for logs.
    pub node_name: String,
    /// The device key; `None` makes every connect a revocation.
    pub device_key: Option<Arc<DeviceKey>>,
    /// Answers retrieve frames; holds the grant verifier.
    pub responder: Arc<Responder>,
    /// Classification sync, if the node has one.
    pub sync: Option<Arc<ClassificationSync>>,
    /// `node_stats` / `node_profile` source, if any.
    pub profile: Option<Arc<dyn ProfileSource>>,
    /// The owner's switches for those frames.
    pub controls: EgressControls,
    /// The log lines forwarded while watched.
    pub logs: Arc<LogBuffer>,
    /// Time.
    pub clock: Arc<dyn Clock>,
    /// Timings.
    pub timing: Timing,
}

/// Why [`RelayClient::run`] returned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunOutcome {
    /// [`RelayClient::stop`] was called.
    Stopped,
    /// The server asked the node to leave the mesh; the rest of the node keeps running.
    Deregistered,
    /// The server asked for a full restart: exit for the supervisor to respawn.
    FullRestart,
    /// The server no longer honours this node: exit with [`EXIT_ACCESS_REVOKED`].
    AccessRevoked(String),
}

/// How one connection ended.
#[derive(Debug)]
enum Ended {
    Closed,
    Stopped,
    Deregistered,
    FullRestart,
}

/// Why one connect failed or ended with a code that changes what happens next.
#[derive(Debug)]
enum Failure {
    Revoked(String),
    Clock(Value),
    Other(String),
}

/// The node's relay connection.
pub struct RelayClient {
    parts: RelayParts,
    stop_tx: watch::Sender<bool>,
    problem: Mutex<Option<Value>>,
    connected: AtomicBool,
    backoff_attempt: AtomicU32,
}

impl std::fmt::Debug for RelayClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RelayClient").field("server_url", &self.parts.server_url).finish()
    }
}

/// Wait until a flag is set (or its sender is gone).
async fn until_true(rx: &mut watch::Receiver<bool>) {
    let _ = rx.wait_for(|v| *v).await;
}

/// `[0, min(max, initial·2^min(attempt,16)))`, uniformly.
pub fn reconnect_delay(attempt: u32, initial: f64, max: f64) -> f64 {
    let ceiling = max.min(initial * 2f64.powi(attempt.min(16) as i32));
    crate::clock::random_unit() * ceiling
}

/// The socket URL for a server base URL.
pub fn ws_url(server_url: &str) -> String {
    let base = server_url.trim_end_matches('/').replace("https://", "wss://").replace("http://", "ws://");
    format!("{base}{RELAY_PATH}")
}

fn clock_problem_from(status: u16, body: Option<&[u8]>) -> Option<Value> {
    if status != 400 {
        return None;
    }
    let answer: Value = serde_json::from_slice(body?).ok()?;
    (answer.get("code").and_then(Value::as_str) == Some(CLOCK_SKEW)).then_some(answer)
}

impl RelayClient {
    /// A client; nothing happens until [`run`](Self::run).
    pub fn new(parts: RelayParts) -> Arc<Self> {
        Arc::new(RelayClient {
            parts,
            stop_tx: watch::channel(false).0,
            problem: Mutex::new(None),
            connected: AtomicBool::new(false),
            backoff_attempt: AtomicU32::new(0),
        })
    }

    /// Why the relay can't connect, for the app to tell the person: the server's own
    /// answer (the clock-skew body). `None` while connected or retrying for another reason.
    pub fn problem(&self) -> Option<Value> {
        self.problem.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Whether the socket is up.
    pub fn is_connected(&self) -> bool {
        self.connected.load(Ordering::SeqCst)
    }

    /// How many reconnects in a row have followed a failed connect or an unhealthy connection
    /// (0 after a healthy one): the exponent of the next wait.
    pub fn backoff_attempt(&self) -> u32 {
        self.backoff_attempt.load(Ordering::SeqCst)
    }

    fn set_problem(&self, value: Option<Value>) {
        *self.problem.lock().unwrap_or_else(|e| e.into_inner()) = value;
    }

    /// Close the connection (1000) and return from [`run`](Self::run).
    pub fn stop(&self) {
        self.stop_tx.send_replace(true);
    }

    fn stopping(&self) -> bool {
        *self.stop_tx.borrow()
    }

    /// Connect and serve until stopped, deregistered, restarted or revoked.
    pub async fn run(self: &Arc<Self>) -> RunOutcome {
        let t = &self.parts.timing;
        let mut attempt: u32 = 0;
        let mut stop = self.stop_tx.subscribe();
        loop {
            if self.stopping() {
                return RunOutcome::Stopped;
            }
            let mut up_since = None;
            let result = self.connect_once(&mut up_since).await;
            if up_since.is_some_and(|since: tokio::time::Instant| since.elapsed() >= t.healthy_after) {
                attempt = 0;
            }
            let wait = match result {
                Ok(Ended::Stopped) => return RunOutcome::Stopped,
                Ok(Ended::Deregistered) => return RunOutcome::Deregistered,
                Ok(Ended::FullRestart) => return RunOutcome::FullRestart,
                Ok(Ended::Closed) => {
                    let wait = reconnect_delay(attempt, t.initial_backoff, t.max_backoff);
                    attempt = attempt.saturating_add(1);
                    wait
                }
                Err(_) if self.stopping() => return RunOutcome::Stopped,
                Err(Failure::Clock(answer)) => {
                    if self.problem().as_ref() != Some(&answer) {
                        let detail =
                            answer.get("detail").and_then(|d| d.as_str()).unwrap_or("the clock is off").to_string();
                        tracing::error!(%detail, "relay: connect refused");
                    }
                    self.set_problem(Some(answer));
                    let wait = reconnect_delay(attempt, t.initial_backoff, t.max_backoff);
                    attempt = attempt.saturating_add(1);
                    wait
                }
                Err(Failure::Revoked(reason)) => {
                    tracing::error!(%reason, code = EXIT_ACCESS_REVOKED, "relay: access revoked; leaving the mesh");
                    return RunOutcome::AccessRevoked(reason);
                }
                Err(Failure::Other(why)) => {
                    let wait = reconnect_delay(attempt, t.initial_backoff, t.max_backoff);
                    tracing::warn!(error = %why, retry_in = wait, "relay: disconnected");
                    attempt = attempt.saturating_add(1);
                    wait
                }
            };
            self.backoff_attempt.store(attempt, Ordering::SeqCst);
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs_f64(wait)) => {}
                _ = until_true(&mut stop) => return RunOutcome::Stopped,
            }
        }
    }

    async fn connect_once(self: &Arc<Self>, up_since: &mut Option<tokio::time::Instant>) -> Result<Ended, Failure> {
        let p = &self.parts;
        let key = p
            .device_key
            .as_ref()
            .ok_or_else(|| Failure::Revoked("no device key: this node must be registered again".into()))?;
        let token = key.fresh(CONNECT_AUDIENCE, p.clock.unix()).map_err(|e| Failure::Other(e.to_string()))?;
        let mut request = ws_url(&p.server_url).into_client_request().map_err(|e| Failure::Other(e.to_string()))?;
        let protocol = HeaderValue::from_str(&token).map_err(|e| Failure::Other(e.to_string()))?;
        request.headers_mut().insert("Sec-WebSocket-Protocol", protocol);
        let config = WebSocketConfig::default()
            .max_message_size(Some(MAX_MESSAGE_BYTES))
            .max_frame_size(Some(MAX_MESSAGE_BYTES));
        tracing::info!(server = %p.server_url, "relay: connecting");
        let (ws, _) = match tokio_tungstenite::connect_async_with_config(request, Some(config), true).await {
            Ok(pair) => pair,
            Err(WsError::Http(response)) => {
                let status = response.status().as_u16();
                if let Some(answer) = clock_problem_from(status, response.body().as_deref()) {
                    return Err(Failure::Clock(answer));
                }
                if status == 401 || status == 403 {
                    return Err(Failure::Revoked(format!("handshake refused with HTTP {status}")));
                }
                return Err(Failure::Other(format!("handshake refused with HTTP {status}")));
            }
            Err(e) => return Err(Failure::Other(e.to_string())),
        };
        tracing::info!(node = %p.node_name, "relay: connected");
        self.set_problem(None);
        self.connected.store(true, Ordering::SeqCst);
        *up_since = Some(tokio::time::Instant::now());
        let ended = self.serve(ws).await;
        self.connected.store(false, Ordering::SeqCst);
        ended
    }

    async fn serve(
        self: &Arc<Self>,
        ws: tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>,
    ) -> Result<Ended, Failure> {
        let p = &self.parts;
        let t = &p.timing;
        let (mut sink, mut stream) = ws.split();
        let (text_tx, mut text_rx) = mpsc::channel::<String>(t.outbound_queue);
        let (ctl_tx, mut ctl_rx) = mpsc::channel::<Message>(8);

        // One writer: control frames (pings, close) first, then queued text.
        let close_timeout = t.close_timeout;
        let writer: JoinHandle<()> = tokio::spawn(async move {
            loop {
                let msg = tokio::select! {
                    biased;
                    m = ctl_rx.recv() => m,
                    m = text_rx.recv() => m.map(Message::text),
                };
                let Some(msg) = msg else { break };
                let closing = matches!(msg, Message::Close(_));
                if sink.send(msg).await.is_err() {
                    return;
                }
                if closing {
                    break;
                }
            }
            let _ = tokio::time::timeout(close_timeout, sink.close()).await;
        });

        let mut tasks: Vec<JoinHandle<()>> = Vec::new();
        // Presence ping.
        {
            let (out, every) = (text_tx.clone(), t.presence_ping);
            tasks.push(tokio::spawn(async move {
                loop {
                    tokio::time::sleep(every).await;
                    if out.send(PING.to_string()).await.is_err() {
                        return;
                    }
                }
            }));
        }
        // Keepalive: a WebSocket ping, and its pong within the timeout.
        let last_pong = Arc::new(AtomicU64::new(0));
        let (dead_tx, mut dead_rx) = watch::channel(false);
        {
            let (ctl, pong, interval, timeout) =
                (ctl_tx.clone(), last_pong.clone(), t.ws_ping_interval, t.ws_ping_timeout);
            tasks.push(tokio::spawn(async move {
                let mut n: u64 = 0;
                loop {
                    tokio::time::sleep(interval).await;
                    n += 1;
                    if ctl.send(Message::Ping(n.to_be_bytes().to_vec().into())).await.is_err() {
                        return;
                    }
                    let deadline = tokio::time::Instant::now() + timeout;
                    while pong.load(Ordering::SeqCst) < n {
                        if tokio::time::Instant::now() >= deadline {
                            dead_tx.send_replace(true);
                            return;
                        }
                        tokio::time::sleep(Duration::from_millis(50).min(timeout)).await;
                    }
                }
            }));
        }
        // Log lines while watched.
        {
            let (out, logs, every, controls) = (text_tx.clone(), p.logs.clone(), t.log_poll, p.controls.clone());
            tasks.push(tokio::spawn(forward_logs(out, logs, controls, every)));
        }
        // node_stats and node_profile. The routing key is per connection: none until the
        // server sends one on this connection.
        let routing_tx = watch::channel::<Option<RoutingConfig>>(None).0;
        if let Some(source) = &p.profile {
            for kind in [Kind::Stats, Kind::Profile] {
                let routing = (kind == Kind::Profile).then(|| routing_tx.subscribe());
                tasks.push(tokio::spawn(frame_loop(
                    source.clone(),
                    kind,
                    p.controls.subscribe(),
                    routing,
                    text_tx.clone(),
                    t.frames_interval,
                )));
            }
        }

        let in_flight: Arc<Mutex<HashMap<u64, CancelToken>>> = Arc::new(Mutex::new(HashMap::new()));
        let mut next_retrieval: u64 = 0;
        let mut stop = self.stop_tx.subscribe();
        let mut closing: Option<(Ended, tokio::time::Instant)> = None;

        let outcome: Result<Ended, Failure> = loop {
            let close_deadline = closing.as_ref().map(|(_, d)| *d);
            let msg = tokio::select! {
                m = stream.next() => m,
                _ = until_true(&mut dead_rx) => {
                    tracing::info!("relay: keepalive ping unanswered; connection lost");
                    break Ok(Ended::Closed);
                }
                _ = until_true(&mut stop), if closing.is_none() => {
                    let _ = ctl_tx.send(Message::Close(Some(CloseFrame { code: CloseCode::Normal, reason: "".into() }))).await;
                    closing = Some((Ended::Stopped, tokio::time::Instant::now() + t.close_timeout));
                    continue;
                }
                _ = async { match close_deadline { Some(d) => tokio::time::sleep_until(d).await, None => std::future::pending().await } } => {
                    break Ok(closing.take().map_or(Ended::Closed, |(e, _)| e));
                }
            };
            let msg = match msg {
                None | Some(Err(_)) => break Ok(closing.take().map_or(Ended::Closed, |(e, _)| e)),
                Some(Ok(m)) => m,
            };
            let text = match msg {
                Message::Text(t) => t.to_string(),
                // json.loads takes bytes too.
                Message::Binary(b) => match String::from_utf8(b.to_vec()) {
                    Ok(t) => t,
                    Err(_) => continue,
                },
                Message::Pong(payload) => {
                    if let Ok(bytes) = <[u8; 8]>::try_from(payload.as_ref()) {
                        last_pong.fetch_max(u64::from_be_bytes(bytes), Ordering::SeqCst);
                    }
                    continue;
                }
                Message::Close(frame) => {
                    let code = frame.as_ref().map(|f| u16::from(f.code));
                    match code {
                        Some(4011) => break Err(Failure::Clock(json!({"code": CLOCK_SKEW, "detail": CLOCK_DETAIL}))),
                        Some(c @ (4001 | 4003)) => {
                            let reason = frame
                                .map(|f| f.reason.to_string())
                                .filter(|r| !r.is_empty())
                                .unwrap_or_else(|| "no reason given".into());
                            break Err(Failure::Revoked(format!("closed by the server with {c}: {reason}")));
                        }
                        _ => {
                            tracing::info!(received = ?code, "relay: connection closed");
                            // The library answers the close; read on until the stream ends.
                            if closing.is_none() {
                                closing = Some((Ended::Closed, tokio::time::Instant::now() + t.close_timeout));
                            }
                            continue;
                        }
                    }
                }
                Message::Ping(_) | Message::Frame(_) => continue,
            };
            if closing.is_some() {
                continue;
            }
            match self.handle(&text, &text_tx, &in_flight, &mut next_retrieval, &routing_tx).await {
                None => {}
                Some(after) => {
                    let _ = ctl_tx
                        .send(Message::Close(Some(CloseFrame { code: CloseCode::Normal, reason: "".into() })))
                        .await;
                    closing = Some((after, tokio::time::Instant::now() + t.close_timeout));
                }
            }
        };

        for task in &tasks {
            task.abort();
        }
        for (_, cancel) in in_flight.lock().unwrap_or_else(|e| e.into_inner()).drain() {
            cancel.cancel();
        }
        drop(text_tx);
        drop(ctl_tx);
        let _ = tokio::time::timeout(t.close_timeout, writer).await;
        outcome
    }

    /// One inbound message. Returns what to do once the connection is closed, if this
    /// message closes it.
    async fn handle(
        self: &Arc<Self>,
        text: &str,
        out: &mpsc::Sender<String>,
        in_flight: &Arc<Mutex<HashMap<u64, CancelToken>>>,
        next_retrieval: &mut u64,
        routing: &watch::Sender<Option<RoutingConfig>>,
    ) -> Option<Ended> {
        let p = &self.parts;
        match Inbound::parse(text) {
            Inbound::Ignored => {}
            Inbound::Ping => {
                let _ = out.send(PONG.to_string()).await;
            }
            Inbound::NodeConfig(Err(_)) => tracing::warn!("relay: unreadable node_config ignored"),
            Inbound::NodeConfig(Ok(config)) => {
                if let Some(v) = p.responder.verifier() {
                    v.configure(&config);
                }
            }
            Inbound::Retrieve { raw_request_id, frame } => {
                let cancel = CancelToken::default();
                let id = *next_retrieval;
                *next_retrieval += 1;
                in_flight.lock().unwrap_or_else(|e| e.into_inner()).insert(id, cancel.clone());
                let (responder, out, in_flight) = (p.responder.clone(), out.clone(), in_flight.clone());
                tokio::spawn(async move {
                    let answer = responder.answer(&raw_request_id, frame, cancel.clone()).await;
                    in_flight.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
                    // A connection that is gone has dropped its writer: the send fails.
                    match serde_json::to_string(&answer) {
                        Ok(text) => {
                            if out.send(text).await.is_err() {
                                tracing::warn!("relay: failed to send retrieve_response: the connection is gone");
                            }
                        }
                        Err(_) => tracing::error!("relay: could not encode a retrieve_response"),
                    }
                });
            }
            Inbound::RoutingKey(Err(_)) => tracing::warn!("relay: unreadable routing_key ignored"),
            Inbound::RoutingKey(Ok(key)) => {
                routing.send_replace(Some(key.config()));
            }
            Inbound::ManifestVersion(frame) => match (&p.sync, frame) {
                (None, _) => tracing::debug!("relay: manifest_version ignored: sync not configured"),
                (Some(_), Err(_)) => tracing::warn!("relay: unreadable manifest_version ignored"),
                (Some(sync), Ok(m)) => {
                    let sync = sync.clone();
                    tokio::spawn(async move { sync.announced(m.version).await });
                }
            },
            Inbound::ManifestUpdate(msg) => match &p.sync {
                None => tracing::debug!("relay: manifest_update ignored: sync not configured"),
                Some(sync) => {
                    let sync = sync.clone();
                    tokio::spawn(async move {
                        let entries = match msg.get("entries") {
                            None => Vec::new(),
                            Some(Value::Array(a)) => a.clone(),
                            Some(_) => {
                                tracing::error!("relay: manifest_update failed: entries is not a list");
                                return;
                            }
                        };
                        let version = match msg.get("version") {
                            None => 0,
                            Some(v) => match crate::frames::whole_number(v) {
                                Some(n) => n,
                                None => {
                                    tracing::error!("relay: manifest_update failed: version is not an integer");
                                    return;
                                }
                            },
                        };
                        let _ = tokio::task::spawn_blocking(move || sync.apply(&entries, version, false)).await;
                    });
                }
            },
            Inbound::Restart => {
                tracing::info!("relay: restart requested by admin; cycling the relay connection");
                return Some(Ended::Closed);
            }
            Inbound::FullRestart => {
                tracing::info!("relay: full restart requested by admin; exiting for the supervisor to respawn");
                return Some(Ended::FullRestart);
            }
            Inbound::WatchStart => start_watching(&p.controls, &p.logs),
            Inbound::WatchStop => p.logs.set_watching(false),
            Inbound::Deregister => {
                tracing::info!("relay: deregister requested by admin; leaving the mesh");
                return Some(Ended::Deregistered);
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    async fn lines_within(rx: &mut mpsc::Receiver<String>, ms: u64) -> Vec<Value> {
        let mut got = Vec::new();
        let deadline = tokio::time::Instant::now() + Duration::from_millis(ms);
        while let Ok(Some(text)) = tokio::time::timeout_at(deadline, rx.recv()).await {
            got.push(serde_json::from_str(&text).unwrap());
        }
        got
    }

    #[tokio::test]
    async fn watch_start_without_the_owners_setting_sends_no_log_line() {
        let (controls, logs) = (EgressControls::default(), Arc::new(LogBuffer::default()));
        assert!(!controls.get().log_watch, "off by default");
        logs.record("a line".into(), 1.0);
        let (tx, mut rx) = mpsc::channel(16);
        let task = tokio::spawn(forward_logs(tx, logs.clone(), controls.clone(), Duration::from_millis(10)));
        start_watching(&controls, &logs);
        assert!(!logs.is_watching());
        assert!(lines_within(&mut rx, 150).await.is_empty());
        task.abort();
    }

    #[tokio::test]
    async fn with_the_setting_lines_flow_and_turning_it_off_stops_them() {
        let (controls, logs) = (EgressControls::default(), Arc::new(LogBuffer::default()));
        controls.set_log_watch(true);
        logs.record("before".into(), 1.0);
        let (tx, mut rx) = mpsc::channel(16);
        let task = tokio::spawn(forward_logs(tx, logs.clone(), controls.clone(), Duration::from_millis(10)));
        start_watching(&controls, &logs);
        assert!(logs.is_watching());
        let got = lines_within(&mut rx, 150).await;
        assert_eq!(got.len(), 1);
        assert_eq!(got[0]["line"], "before");
        logs.record("during".into(), 2.0);
        assert_eq!(lines_within(&mut rx, 150).await[0]["line"], "during");
        // The owner turns it off mid-watch.
        controls.set_log_watch(false);
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert!(!logs.is_watching(), "the watch ended");
        logs.record("after".into(), 3.0);
        assert!(lines_within(&mut rx, 150).await.is_empty());
        // Turned back on, it stays off until the admin asks again.
        controls.set_log_watch(true);
        assert!(lines_within(&mut rx, 100).await.is_empty());
        start_watching(&controls, &logs);
        assert_eq!(lines_within(&mut rx, 150).await.last().map(|l| l["line"].clone()), Some(json!("after")));
        task.abort();
    }

    #[test]
    fn the_url_never_carries_the_token() {
        assert_eq!(ws_url("https://server.example/"), "wss://server.example/relay/aligner");
        assert_eq!(ws_url("http://127.0.0.1:8080"), "ws://127.0.0.1:8080/relay/aligner");
        assert_eq!(ws_url("wss://x"), "wss://x/relay/aligner");
    }

    #[test]
    fn each_wait_is_drawn_from_zero_to_the_capped_ceiling() {
        for (attempt, ceiling) in [(0, 2.0), (1, 4.0), (4, 32.0), (5, 60.0), (10_000, 60.0)] {
            let waits: Vec<f64> = (0..2000).map(|_| reconnect_delay(attempt, 2.0, 60.0)).collect();
            assert!(waits.iter().all(|w| (0.0..ceiling).contains(w)), "attempt {attempt}");
            let (lo, hi) = waits.iter().fold((f64::MAX, 0.0f64), |(lo, hi), w| (lo.min(*w), hi.max(*w)));
            assert!(lo < ceiling * 0.1 && hi > ceiling * 0.9, "the whole window is used, attempt {attempt}");
        }
    }

    #[test]
    fn only_a_400_with_the_clock_code_is_a_clock_problem() {
        let body = serde_json::to_vec(&json!({"code": "clock_skew", "detail": "x"})).unwrap();
        assert!(clock_problem_from(400, Some(&body)).is_some());
        assert!(clock_problem_from(403, Some(&body)).is_none());
        assert!(clock_problem_from(400, Some(b"not json")).is_none());
        assert!(clock_problem_from(400, None).is_none());
        assert!(clock_problem_from(400, Some(br#"{"code": "other"}"#)).is_none());
    }
}
