//! The local HTTP API on 127.0.0.1: the routes the agent and the desktop app call on the
//! Python aligner (same paths and JSON shapes), plus the ledger, the governor and a search
//! route for local testing. Every route but `/health` needs `X-Admin-Token`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::{Path as UrlPath, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use governor::Priority;
use relay::client::RelayClient;
use relay::grants::GrantVerifier;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::ingestor::{list_tree, now_rfc3339, Ingestor};
use crate::levels::{from_index, to_index};
use crate::node::Node;
use crate::paths::{key_of, resolve};
use crate::sources::{AddError, Kind, Source};

/// What the routes share.
pub struct App {
    /// The node.
    pub node: Arc<Node>,
    /// Its ingestion.
    pub ingest: Arc<Ingestor>,
    /// The admin token.
    pub token: String,
    /// The relay client, when the node has an identity.
    pub relay: Option<Arc<RelayClient>>,
    /// The grant verifier, when the node has an identity.
    pub verifier: Option<Arc<GrantVerifier>>,
    /// Where the storage key is kept, for `/health`.
    pub at_rest: AtRest,
    /// One `PUT /egress` at a time (read, change, save).
    egress_lock: Mutex<()>,
    /// `/reindex/pending`'s cache.
    pending_cache: Mutex<Option<(Instant, Value)>>,
    /// `/health`'s `size_report`, which reads every page of the index: set only by `/health?fresh=true`.
    size_cache: Mutex<Option<(Instant, Value)>>,
}

/// The index's size report as `/health` returns it: bytes per part, and per file class
/// (the ingest crate's `FileClass`, lower case).
pub fn size_report_json(r: &index::SizeReport) -> Value {
    let classes: serde_json::Map<String, Value> = r
        .classes
        .iter()
        .map(|(k, c)| {
            (
                k.clone(),
                json!({
                    "files": c.files,
                    "source_bytes": c.source_bytes,
                    "chunks": c.chunks,
                    "covered_text_bytes": c.covered_text_bytes,
                    "doc_text_bytes": c.doc_text_bytes,
                    "est_index_bytes": c.est_index_bytes,
                }),
            )
        })
        .collect();
    json!({
        "parts": r.parts,
        "total_bytes": r.total(),
        "free_bytes": r.free,
        "file_bytes": r.file_bytes,
        "wal_bytes": r.wal_bytes,
        "chunks": r.chunks,
        "texts": r.texts,
        "covered_text_bytes": r.covered_text_bytes,
        "indexed_file_bytes": r.indexed_file_bytes,
        "classes": classes,
    })
}

fn size_report(node: &Node) -> Value {
    let by_class =
        |p: &str| format!("{:?}", ingest::FileClass::from_path(std::path::Path::new(p))).to_ascii_lowercase();
    match node.index.reader().and_then(|r| r.size_report_by_class(&by_class)) {
        Ok(r) => size_report_json(&r),
        Err(_) => Value::Null,
    }
}

/// How the stores are protected at rest, as `/health` reports it (`at_rest`).
#[derive(Debug, Clone, Copy)]
pub struct AtRest {
    /// `os_keystore` or `file` (headless).
    pub key_store: &'static str,
    /// The agent handed the key over (`--secrets-stdin`).
    pub from_agent: bool,
}

impl App {
    /// The shared state.
    pub fn new(
        node: Arc<Node>,
        ingest: Arc<Ingestor>,
        token: String,
        relay: Option<Arc<RelayClient>>,
        verifier: Option<Arc<GrantVerifier>>,
        at_rest: AtRest,
    ) -> Arc<App> {
        Arc::new(App {
            node,
            ingest,
            token,
            relay,
            verifier,
            at_rest,
            egress_lock: Mutex::new(()),
            pending_cache: Mutex::new(None),
            size_cache: Mutex::new(None),
        })
    }
}

type Shared = Arc<App>;

fn detail(code: StatusCode, msg: impl Into<String>) -> Response {
    (code, Json(json!({ "detail": msg.into() }))).into_response()
}

fn authorised(app: &App, headers: &HeaderMap) -> bool {
    let Some(given) = headers.get("x-admin-token").and_then(|v| v.to_str().ok()) else { return false };
    // Constant-time comparison of the SHA-256 digests (equal length, so no length leak).
    let a = ring::digest::digest(&ring::digest::SHA256, given.as_bytes());
    let b = ring::digest::digest(&ring::digest::SHA256, app.token.as_bytes());
    a.as_ref().iter().zip(b.as_ref()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

macro_rules! guard {
    ($app:expr, $headers:expr) => {
        if !authorised(&$app, &$headers) {
            return detail(StatusCode::UNAUTHORIZED, "Missing or invalid X-Admin-Token header");
        }
    };
}

// The error is the HTTP response a handler returns as is: the usual axum shape, on a cold path.
#[allow(clippy::result_large_err)]
async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Result<T, Response> {
    tokio::task::spawn_blocking(f).await.map_err(|e| detail(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))
}

/// The router.
pub fn router(app: Shared) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/reindex", post(reindex))
        .route("/reindex/status", get(reindex_status))
        .route("/reindex/pending", get(reindex_pending))
        .route("/swarmignore", get(get_ignore).put(put_ignore))
        .route("/security/manifest", get(security_manifest))
        .route("/security/retag/status", get(retag_status))
        .route("/security/tree", get(security_tree))
        .route("/security/file", get(security_file))
        .route("/sources", get(list_sources).post(add_source))
        .route("/sources/{id}", delete(delete_source))
        .route("/sources/ingest", post(ingest_source))
        .route("/sources/link", post(link_source))
        .route("/sources/links", get(list_links))
        .route("/gdrive/sync", post(gdrive_sync))
        .route("/gdrive/status", get(gdrive_status))
        .route("/ledger", get(ledger_counts))
        .route("/ledger/files", get(ledger_files))
        .route("/governor", get(governor_status))
        .route("/governor/pause", post(governor_pause))
        .route("/governor/resume", post(governor_resume))
        .route("/governor/auto", post(governor_auto))
        .route("/search", get(search))
        .route("/egress", get(get_egress).put(put_egress))
        .with_state(app)
}

/// Chunks in the index (exact; one short read on the writer connection).
pub fn chunk_count(node: &Node) -> i64 {
    node.index
        .writer()
        .transaction(|t| Ok(t.conn().query_row("SELECT count(*) FROM chunks", [], |r| r.get::<_, i64>(0))?))
        .unwrap_or(0)
}

fn relay_auth(app: &App) -> &'static str {
    match (&app.relay, &app.verifier) {
        (None, _) => {
            if relay::grants::NodeIdentity::from_environment().is_some() {
                "unregistered"
            } else {
                "local"
            }
        }
        (Some(_), None) => "unregistered",
        (Some(_), Some(v)) => {
            if v.floor().is_some() {
                "grants"
            } else {
                "waiting"
            }
        }
    }
}

/// A `?fresh=true` call within this long of the last scan gets that report back instead of scanning again.
const SIZE_REPORT_MIN_INTERVAL: std::time::Duration = std::time::Duration::from_secs(30);

#[derive(Deserialize)]
struct HealthQuery {
    /// Compute `size_report` now (it scans every index page, warming them). Needs `X-Admin-Token`, at most once per
    /// 30 s. Without it `/health` never scans.
    #[serde(default)]
    fresh: bool,
}

/// `GET /health`. Readiness polls hit this, so an ordinary call never scans the index: `size_report` is the
/// last report computed by a `?fresh=true` call, or `null` if none exists yet. Only `?fresh=true` computes it.
async fn health(State(app): State<Shared>, headers: HeaderMap, Query(q): Query<HealthQuery>) -> Response {
    // `/health` takes no token, so any web page can reach it: only a caller with the admin token may ask for a
    // scan, and even then not more often than `SIZE_REPORT_MIN_INTERVAL`.
    let fresh = q.fresh && authorised(&app, &headers);
    let a = app.clone();
    let body = blocking(move || {
        let node = &a.node;
        let counts = node.index.reader().and_then(|r| r.ledger_counts()).unwrap_or_default();
        let busy = !a.ingest.idle();
        let sync = node.rules.sync();
        let manifest = node.rules.manifest();
        let min_clearance = manifest
            .files
            .values()
            .filter_map(|r| match r {
                relay::classifications::FileRule::Whole(l) => Some(*l),
                relay::classifications::FileRule::Ranges(r) => r.values().min().copied(),
            })
            .chain(manifest.folders.values().copied())
            .chain(std::iter::once(node.rules.default_level()))
            .min()
            .unwrap_or(relay::clearance::Clearance::MIN);
        let size = {
            let mut c = a.size_cache.lock().unwrap_or_else(|e| e.into_inner());
            let recent = c.as_ref().is_some_and(|(at, _)| at.elapsed() < SIZE_REPORT_MIN_INTERVAL);
            if fresh && !recent {
                let v = size_report(node);
                *c = Some((Instant::now(), v.clone()));
                v
            } else {
                c.as_ref().map(|(_, v)| v.clone()).unwrap_or(Value::Null)
            }
        };
        let size_age = a.size_cache.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|(at, _)| at.elapsed().as_secs_f64());
        json!({
            "status": "ok",
            "size_report": size,
            "size_report_age_s": size_age,
            "phase": if busy { "indexing" } else { "ready" },
            "chunk_count": chunk_count(node),
            "reindex_in_progress": busy,
            "last_reindex": node.last_completed.read().ok().and_then(|l| l.clone()),
            "min_clearance": min_clearance.level(),
            "relay_auth": relay_auth(&a),
            "relay_problem": a.relay.as_ref().and_then(|r| r.problem()),
            "manifest_version": sync.map(|s| s.applied_version()).unwrap_or(0),
            "classifications_synced": node.rules.is_synced(),
            "node_id": std::env::var("SWARM_NODE_ID").unwrap_or_default(),
            "last_ingest": { "chunks": a.ingest.progress.chunks.load(std::sync::atomic::Ordering::SeqCst) },
            "ledger": { "indexed": counts.indexed, "skipped": counts.skipped, "failed": counts.failed, "stale": counts.stale },
            "governor": a.ingest.gov.status().text(),
            "model": node.identity.to_string(),
            "implementation": "rust",
            "at_rest": { "encrypted": true, "key_store": a.at_rest.key_store, "from_agent": a.at_rest.from_agent },
        })
    })
    .await;
    match body {
        Ok(b) => Json(b).into_response(),
        Err(r) => r,
    }
}

#[derive(Deserialize)]
struct ReindexQuery {
    #[serde(default)]
    full: bool,
}

/// Queues every registered source again; `full` re-reads every file even when the ledger
/// says it is unchanged (texts that did not change keep their vectors).
pub fn reindex_all(ingest: &Arc<Ingestor>, full: bool) {
    let p = &ingest.progress;
    p.queued.store(0, std::sync::atomic::Ordering::SeqCst);
    p.finished.store(0, std::sync::atomic::Ordering::SeqCst);
    if full {
        if let Some(s) = ingest.syncer() {
            s.trigger(gdrive::Trigger { recheck_all: true, force: true });
        }
    }
    if !full {
        ingest.reconcile_all();
        return;
    }
    let me = ingest.clone();
    p.scanning.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    std::thread::spawn(move || {
        for s in me.node.registry.list() {
            match s.only_file() {
                Some(only) => me.submit(&s, &only, true, Priority::Normal, true),
                None => {
                    for l in list_tree(&s.root(), &me.node.ignore) {
                        me.submit(&s, &l.rel_path, true, Priority::Normal, true);
                    }
                    me.reconcile_one(&s); // and what is gone
                }
            }
        }
        me.progress.scanning.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    });
}

async fn reindex(State(app): State<Shared>, headers: HeaderMap, Query(q): Query<ReindexQuery>) -> Response {
    guard!(app, headers);
    if !app.ingest.idle() {
        return detail(StatusCode::CONFLICT, "A re-index is already in progress");
    }
    app.node.held.lock().unwrap_or_else(|e| e.into_inner()).clear();
    reindex_all(&app.ingest, q.full);
    Json(json!({ "queued": true, "full": q.full })).into_response()
}

async fn reindex_status(State(app): State<Shared>, headers: HeaderMap) -> Response {
    guard!(app, headers);
    use std::sync::atomic::Ordering::SeqCst;
    let p = &app.ingest.progress;
    let (done, total) = (p.finished.load(SeqCst), p.queued.load(SeqCst).max(p.finished.load(SeqCst)));
    let busy = !app.ingest.idle();
    // Progress counts files (the queue holds files, not chunks); the field names are the
    // Python aligner's.
    Json(json!({
        "in_progress": busy,
        "last_completed": app.node.last_completed.read().ok().and_then(|l| l.clone()),
        "last_result": { "chunks": p.chunks.load(SeqCst) },
        "progress": {
            "done_chunks": done,
            "total_chunks": total,
            "phase": if busy { "indexing" } else { "idle" },
            "pct": (done * 100).checked_div(total).unwrap_or(0),
            "unit": "files",
        },
    }))
    .into_response()
}

async fn reindex_pending(State(app): State<Shared>, headers: HeaderMap) -> Response {
    guard!(app, headers);
    let now = now_rfc3339();
    if !app.ingest.idle() {
        return Json(
            json!({ "count": 0, "created": 0, "changed": 0, "deleted": 0, "in_progress": true, "checked_at": now }),
        )
        .into_response();
    }
    if let Some((at, body)) = app.pending_cache.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        if at.elapsed() < Duration::from_secs(10) {
            return Json(body.clone()).into_response();
        }
    }
    let a = app.clone();
    let counts = blocking(move || {
        let (mut created, mut changed, mut deleted) = (0u64, 0u64, 0u64);
        for s in a.node.registry.list() {
            let Ok(sid) = a.ingest.sid(&s) else { continue };
            let listing = match s.only_file() {
                Some(only) => {
                    let p = s.path_buf();
                    index::stat_path(&p).map(|stat| vec![index::Listed { rel_path: only, stat }]).unwrap_or_default()
                }
                None => list_tree(&s.root(), &a.node.ignore),
            };
            if s.only_file().is_some() {
                // A file source shares its directory's ledger rows; compare just the one file.
                let rel = s.only_file().unwrap_or_default();
                let row = a.node.index.reader().ok().and_then(|r| r.file_by_path(sid, &rel).ok().flatten());
                match (listing.first(), row) {
                    (Some(_), None) => created += 1,
                    (Some(l), Some(r)) if l.stat != r.stat => changed += 1,
                    (None, Some(_)) => deleted += 1,
                    _ => {}
                }
                continue;
            }
            let _ = a.node.index.reader().and_then(|r| {
                r.reconcile(sid, listing, |c| match c {
                    index::Change::New { .. } => created += 1,
                    index::Change::Changed { .. } => changed += 1,
                    index::Change::Gone { .. } => deleted += 1,
                    index::Change::Unchanged { .. } => {}
                })
            });
        }
        (created, changed, deleted)
    })
    .await;
    let (created, changed, deleted) = match counts {
        Ok(c) => c,
        Err(r) => return r,
    };
    let body = json!({ "count": created + changed + deleted, "created": created, "changed": changed, "deleted": deleted, "in_progress": false, "checked_at": now });
    *app.pending_cache.lock().unwrap_or_else(|e| e.into_inner()) = Some((Instant::now(), body.clone()));
    Json(body).into_response()
}

async fn get_ignore(State(app): State<Shared>, headers: HeaderMap) -> Response {
    guard!(app, headers);
    Json(json!({ "content": app.node.ignore.raw() })).into_response()
}

#[derive(Deserialize)]
struct IgnoreBody {
    content: String,
}

async fn put_ignore(State(app): State<Shared>, headers: HeaderMap, Json(body): Json<IgnoreBody>) -> Response {
    guard!(app, headers);
    match app.node.ignore.save(&body.content) {
        Ok(raw) => {
            // Unlike the Python aligner, newly excluded files leave the index at once: the
            // reconciliation drops whatever the listing no longer holds.
            app.ingest.reconcile_all();
            Json(json!({ "content": raw, "hint": "Files now excluded are being removed from the index." }))
                .into_response()
        }
        Err(e) => detail(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn security_manifest(State(app): State<Shared>, headers: HeaderMap) -> Response {
    guard!(app, headers);
    let version = app.node.rules.sync().map(|s| s.applied_version()).unwrap_or(0);
    Json(json!({ "version": version, "manifest": app.node.rules.manifest().to_json() })).into_response()
}

async fn retag_status(State(app): State<Shared>, headers: HeaderMap) -> Response {
    guard!(app, headers);
    use relay::classifications::RulesTarget;
    match app.node.rules.retag_progress() {
        Some(p) => Json(json!({ "in_progress": p.in_progress, "total": p.total, "done": p.done, "changed": p.done }))
            .into_response(),
        None => Json(json!({ "in_progress": false, "total": 0, "done": 0, "changed": 0 })).into_response(),
    }
}

const FILE_CLASSES: &str = include_str!("../../../../shared/src/swarm_contracts/data/file_classes.json");

/// `(mode, reason)`: `lines` when line-range rules mean what they say, else `whole_file` with
/// the reason to show (`security/file_classes.py`, from the shared policy). Formats this node
/// reads through a converter that the shared policy does not list are whole-file too: their
/// line numbers index converted text.
pub fn classification_mode(path: &str) -> (&'static str, String) {
    let suffix = Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| format!(".{}", e.to_ascii_lowercase()))
        .unwrap_or_default();
    let policy: Value = serde_json::from_str(FILE_CLASSES).unwrap_or(Value::Null);
    if let Some(groups) = policy.get("whole_file_only").and_then(|g| g.as_object()) {
        for (group, exts) in groups {
            if exts.as_array().is_some_and(|a| a.iter().any(|e| e.as_str() == Some(suffix.as_str()))) {
                let reason =
                    policy.get("reasons").and_then(|r| r.get(group)).and_then(|r| r.as_str()).unwrap_or("").to_string();
                return ("whole_file", reason);
            }
        }
    }
    if ingest::FileClass::from_path(Path::new(path)).needs_converter() {
        let reason =
            policy.get("reasons").and_then(|r| r.get("converted")).and_then(|r| r.as_str()).unwrap_or("").to_string();
        return ("whole_file", reason);
    }
    ("lines", String::new())
}

#[derive(Deserialize)]
struct TreeQuery {
    path: String,
    #[serde(default = "default_limit")]
    limit: usize,
}

fn default_limit() -> usize {
    2000
}

async fn security_tree(State(app): State<Shared>, headers: HeaderMap, Query(q): Query<TreeQuery>) -> Response {
    guard!(app, headers);
    let root = resolve(Path::new(q.path.trim()));
    let rkey = key_of(&root);
    let registered =
        app.node.registry.list().iter().any(|s| rkey == s.path || rkey.starts_with(&format!("{}/", s.path)));
    if !registered {
        return detail(StatusCode::NOT_FOUND, "Not a registered source");
    }
    if !root.is_dir() {
        return detail(StatusCode::BAD_REQUEST, "Not a directory");
    }
    let a = app.clone();
    let out = blocking(move || {
        let all = list_tree(&root, &a.node.ignore);
        let total = all.len();
        let files: Vec<Value> = all
            .iter()
            .take(q.limit)
            .map(|l| {
                let (mode, reason) = classification_mode(&l.rel_path);
                json!({ "key": key_of(&root.join(&l.rel_path)), "rel": l.rel_path, "size": l.stat.size, "mode": mode, "reason": reason })
            })
            .collect();
        json!({ "root": key_of(&root), "files": files, "total": total, "truncated": total > q.limit })
    })
    .await;
    match out {
        Ok(v) => Json(v).into_response(),
        Err(r) => r,
    }
}

#[derive(Deserialize)]
struct FileQuery {
    path: String,
    #[serde(default = "default_lines")]
    max_lines: usize,
}

fn default_lines() -> usize {
    5000
}

async fn security_file(State(app): State<Shared>, headers: HeaderMap, Query(q): Query<FileQuery>) -> Response {
    guard!(app, headers);
    let rel = q.path.trim().replace('\\', "/");
    if rel.is_empty() || rel.split('/').any(|p| p == "..") {
        return detail(StatusCode::BAD_REQUEST, "Invalid path");
    }
    // An absolute key, or a path relative to one of the sources.
    let candidates: Vec<PathBuf> = if Path::new(&rel).is_absolute() {
        vec![PathBuf::from(&rel)]
    } else {
        app.node.registry.list().iter().map(|s| s.root().join(&rel)).collect()
    };
    let Some(resolved) =
        candidates.into_iter().find(|p| p.is_file() && app.node.registry.locate(&resolve(p)).is_some())
    else {
        return detail(StatusCode::NOT_FOUND, "File is not part of an indexed source");
    };
    let (mode, reason) = classification_mode(&rel);
    if mode != "lines" {
        return Json(
            json!({ "path": rel, "mode": mode, "reason": reason, "lines": [], "total_lines": 0, "truncated": false }),
        )
        .into_response();
    }
    let Ok(bytes) = std::fs::read(&resolved) else { return detail(StatusCode::NOT_FOUND, "Could not read file") };
    let Ok(text) = String::from_utf8(bytes) else {
        return detail(StatusCode::NOT_FOUND, "File could not be read as text");
    };
    let all: Vec<&str> = text.lines().collect();
    let lines: Vec<Value> =
        all.iter().take(q.max_lines).enumerate().map(|(i, l)| json!({ "n": i + 1, "text": l })).collect();
    Json(json!({ "path": rel, "mode": mode, "reason": "", "lines": lines, "total_lines": all.len(), "truncated": all.len() > q.max_lines })).into_response()
}

fn source_json(s: &Source) -> Value {
    json!({ "id": s.id, "path": s.path, "kind": s.kind.as_str() })
}

async fn list_sources(State(app): State<Shared>, headers: HeaderMap) -> Response {
    guard!(app, headers);
    Json(Value::Array(app.node.registry.list().iter().map(source_json).collect())).into_response()
}

#[derive(Deserialize)]
struct PathBody {
    path: String,
}

async fn add_source(State(app): State<Shared>, headers: HeaderMap, Json(body): Json<PathBody>) -> Response {
    guard!(app, headers);
    match app.node.registry.add(Path::new(&body.path)) {
        Ok(s) => {
            // Registered and watched, not read: reading waits for POST /sources/ingest, so
            // nothing is served before the owner had a chance to classify it.
            app.node.held.lock().unwrap_or_else(|e| e.into_inner()).insert(s.id.clone());
            app.ingest.rewatch();
            Json(source_json(&s)).into_response()
        }
        Err(AddError::NotFound(m)) => detail(StatusCode::NOT_FOUND, m),
        Err(AddError::Conflict { message, reason, existing_path }) => (
            StatusCode::CONFLICT,
            Json(json!({ "detail": { "message": message, "reason": reason, "existing_path": existing_path } })),
        )
            .into_response(),
        Err(AddError::Io(m)) => detail(StatusCode::INTERNAL_SERVER_ERROR, m),
    }
}

async fn ingest_source(State(app): State<Shared>, headers: HeaderMap, Json(body): Json<PathBody>) -> Response {
    guard!(app, headers);
    let Some(source) = app.node.registry.find_by_path(&body.path) else {
        return detail(StatusCode::NOT_FOUND, format!("No registered source at {:?}", body.path));
    };
    app.node.held.lock().unwrap_or_else(|e| e.into_inner()).remove(&source.id);
    app.ingest.reconcile_source(source.clone());
    (StatusCode::ACCEPTED, Json(json!({ "path": source.path, "status": "started" }))).into_response()
}

async fn delete_source(State(app): State<Shared>, headers: HeaderMap, UrlPath(id): UrlPath<String>) -> Response {
    guard!(app, headers);
    let removed = match app.node.registry.remove(&id) {
        Ok(Some(s)) => s,
        Ok(None) => return detail(StatusCode::NOT_FOUND, format!("No source with id {id}")),
        Err(e) => return detail(StatusCode::INTERNAL_SERVER_ERROR, e),
    };
    app.ingest.unwatch(&removed);
    app.ingest.rewatch();
    let a = app.clone();
    let r = removed.clone();
    let _ = blocking(move || {
        a.ingest.forget_source(&r);
        // Links touching it go too.
        let mut links = crate::links::load(&a.node.home.links_file());
        links.retain(|f, d| *f != r.path && d.trim_end_matches('/') != r.path);
        let _ = crate::links::save(&a.node.home.links_file(), &links);
        a.node.rules.set_links(links);
    })
    .await;
    Json(json!({ "removed": true, "id": removed.id, "path": removed.path })).into_response()
}

#[derive(Deserialize)]
struct LinkBody {
    file_path: String,
    folder_path: String,
}

async fn link_source(State(app): State<Shared>, headers: HeaderMap, Json(body): Json<LinkBody>) -> Response {
    guard!(app, headers);
    let Some(file) = app.node.registry.find_by_path(&body.file_path) else {
        return detail(StatusCode::NOT_FOUND, format!("No registered source at {:?}", body.file_path));
    };
    if file.kind != Kind::File {
        return detail(StatusCode::BAD_REQUEST, "Only a file source can be linked to a folder");
    }
    let Some(folder) = app.node.registry.find_by_path(&body.folder_path) else {
        return detail(StatusCode::NOT_FOUND, format!("No registered source at {:?}", body.folder_path));
    };
    if folder.kind != Kind::Directory {
        return detail(StatusCode::BAD_REQUEST, "Can only link a file to a folder (directory) source");
    }
    let mut links = crate::links::load(&app.node.home.links_file());
    links.insert(file.path.clone(), folder.path.clone());
    if let Err(e) = crate::links::save(&app.node.home.links_file(), &links) {
        return detail(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    }
    app.node.rules.set_links(links);
    // The file takes the folder's level now: re-examine it.
    app.ingest.submit(&file, &file.only_file().unwrap_or_default(), false, Priority::High, false);
    (StatusCode::ACCEPTED, Json(json!({ "file_path": file.path, "folder_path": folder.path }))).into_response()
}

async fn list_links(State(app): State<Shared>, headers: HeaderMap) -> Response {
    guard!(app, headers);
    let links: BTreeMap<String, String> = crate::links::load(&app.node.home.links_file());
    Json(Value::Array(links.into_iter().map(|(f, d)| json!({ "file_path": f, "folder_path": d })).collect()))
        .into_response()
}

async fn gdrive_sync(State(app): State<Shared>, headers: HeaderMap) -> Response {
    guard!(app, headers);
    match app.ingest.syncer() {
        Some(s) => {
            s.trigger(gdrive::Trigger { recheck_all: true, force: false });
            (StatusCode::ACCEPTED, Json(json!({ "status": "sync_started" }))).into_response()
        }
        None => (StatusCode::ACCEPTED, Json(json!({ "status": "not_configured" }))).into_response(),
    }
}

async fn gdrive_status(State(app): State<Shared>, headers: HeaderMap) -> Response {
    guard!(app, headers);
    let mut body = match app.ingest.syncer() {
        Some(s) => serde_json::to_value(s.status()).unwrap_or_else(|_| json!({})),
        None => json!({}),
    };
    if let Value::Object(m) = &mut body {
        m.insert("configured".into(), Value::Bool(app.ingest.syncer().is_some()));
    }
    Json(body).into_response()
}

async fn ledger_counts(State(app): State<Shared>, headers: HeaderMap) -> Response {
    guard!(app, headers);
    match app.node.index.reader().and_then(|r| r.ledger_counts()) {
        Ok(c) => Json(json!({ "indexed": c.indexed, "skipped": c.skipped, "failed": c.failed, "stale": c.stale, "chunks": chunk_count(&app.node) })).into_response(),
        Err(e) => detail(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

#[derive(Deserialize)]
struct LedgerQuery {
    status: Option<String>,
    #[serde(default)]
    after: i64,
    #[serde(default = "default_page")]
    limit: usize,
}

fn default_page() -> usize {
    100
}

fn status_name(s: index::Status) -> &'static str {
    match s {
        index::Status::Indexed => "indexed",
        index::Status::Skipped => "skipped",
        index::Status::Failed => "failed",
        index::Status::Stale => "stale",
    }
}

async fn ledger_files(State(app): State<Shared>, headers: HeaderMap, Query(q): Query<LedgerQuery>) -> Response {
    guard!(app, headers);
    let status = match q.status.as_deref() {
        None | Some("") | Some("all") => None,
        Some("indexed") => Some(index::Status::Indexed),
        Some("skipped") => Some(index::Status::Skipped),
        Some("failed") => Some(index::Status::Failed),
        Some("stale") => Some(index::Status::Stale),
        Some(other) => return detail(StatusCode::BAD_REQUEST, format!("unknown status {other:?}")),
    };
    let limit = q.limit.clamp(1, 1000);
    let reader = match app.node.index.reader() {
        Ok(r) => r,
        Err(e) => return detail(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    let page = match reader.ledger_page(status, q.after, limit) {
        Ok(p) => p,
        Err(e) => return detail(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    let next = if page.len() == limit { page.last().map(|f| f.file_id) } else { None };
    let files: Vec<Value> = page
        .iter()
        .map(|f| {
            let root = reader.source_root(f.source_id).ok().flatten().unwrap_or_default();
            json!({
                "file_id": f.file_id,
                "path": key_of(&Path::new(&root).join(&f.rel_path)),
                "rel": f.rel_path,
                "status": status_name(f.status),
                "reason": f.reason,
                "size": f.stat.size,
                "converter": f.converter,
                "level": from_index(f.level).level(),
                "indexed_at": f.indexed_at,
            })
        })
        .collect();
    Json(json!({ "files": files, "next_after": next })).into_response()
}

async fn governor_status(State(app): State<Shared>, headers: HeaderMap) -> Response {
    guard!(app, headers);
    let g = &app.ingest.gov;
    let s = g.stats();
    Json(json!({
        "text": g.status().text(),
        "status": g.status(),
        "queued": s.queued, "running": s.running, "done": s.done, "skipped": s.skipped,
        "failed": s.failed, "cancelled": s.cancelled,
        "budget": { "workers": g.budget().workers, "embed_threads": g.budget().embed_threads, "query_threads": g.budget().query_threads },
    }))
    .into_response()
}

async fn governor_pause(State(app): State<Shared>, headers: HeaderMap) -> Response {
    guard!(app, headers);
    Json(json!({ "text": app.ingest.gov.pause_now().text() })).into_response()
}

#[derive(Deserialize, Default)]
struct ResumeBody {
    for_seconds: Option<u64>,
}

async fn governor_resume(State(app): State<Shared>, headers: HeaderMap, body: Option<Json<ResumeBody>>) -> Response {
    guard!(app, headers);
    let for_ = body.and_then(|b| b.0.for_seconds).map(Duration::from_secs);
    Json(json!({ "text": app.ingest.gov.run_now(for_).text() })).into_response()
}

async fn governor_auto(State(app): State<Shared>, headers: HeaderMap) -> Response {
    guard!(app, headers);
    Json(json!({ "text": app.ingest.gov.clear_override().text() })).into_response()
}

#[derive(Deserialize)]
struct SearchQuery {
    q: String,
    level: Option<String>,
    #[serde(default = "default_k")]
    k: usize,
    #[serde(rename = "type")]
    query_type: Option<String>,
    verticals: Option<String>,
    /// Time budget in ms (default 4000); for cold-start measurement, see `cli::local_search_budget`.
    budget_ms: Option<u64>,
}

fn default_k() -> usize {
    5
}

/// Local search for testing: the same handler the relay uses, at `level` (default `A`).
async fn search(State(app): State<Shared>, headers: HeaderMap, Query(q): Query<SearchQuery>) -> Response {
    guard!(app, headers);
    let level = match relay::clearance::Clearance::parse(q.level.as_deref().unwrap_or("A")) {
        Ok(l) => l,
        Err(_) => return detail(StatusCode::BAD_REQUEST, "invalid level"),
    };
    let a = app.clone();
    // Sources in the form the relay sends them (`<root label>/<path under the root>`), by the
    // relay's own handler setting. `/ledger/files` and `/security/tree` keep absolute paths:
    // they are the owner's file browsers on the owner's own machine.
    let out = blocking(move || {
        crate::cli::local_search_budget(
            &a.node,
            &q.q,
            level,
            q.k,
            q.query_type.as_deref(),
            q.verticals.as_deref(),
            true,
            q.budget_ms,
        )
    })
    .await;
    match out {
        Ok(Ok(v)) => Json(v).into_response(),
        Ok(Err(e)) => detail(StatusCode::BAD_REQUEST, e),
        Err(r) => r,
    }
}

/// The level score of a clearance (for tests).
pub fn level_score(c: relay::clearance::Clearance) -> i64 {
    to_index(c)
}

/// The owner's switches (`stats`, `profile`, `bloom`, `log_watch`).
async fn get_egress(State(app): State<Shared>, headers: HeaderMap) -> Response {
    guard!(app, headers);
    Json(crate::egress::to_json(&app.node.egress.get())).into_response()
}

/// Partial update: live on the connection at once, then saved (a failed save is a warning).
async fn put_egress(
    State(app): State<Shared>,
    headers: HeaderMap,
    Json(change): Json<crate::egress::Change>,
) -> Response {
    guard!(app, headers);
    let a = app.clone();
    let saved = match blocking(move || {
        let _one_at_a_time = a.egress_lock.lock().unwrap_or_else(|e| e.into_inner());
        crate::egress::apply(&a.node.home, &a.node.egress, change)
    })
    .await
    {
        Ok(s) => s,
        Err(r) => return r,
    };
    let e = app.node.egress.get();
    crate::nodelog::event(
        crate::nodelog::Level::Info,
        "egress setting changed",
        &[
            crate::nodelog::stream("stats", e.stats),
            crate::nodelog::stream("profile", e.profile),
            crate::nodelog::stream("bloom", e.bloom),
            crate::nodelog::stream("log_watch", e.log_watch),
        ],
    );
    let mut body = crate::egress::to_json(&e);
    if let Err(msg) = saved {
        body["warning"] = json!(msg);
    }
    Json(body).into_response()
}
