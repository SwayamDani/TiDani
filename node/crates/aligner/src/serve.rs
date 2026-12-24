//! `aligner serve`: the long-running node. Opens the stores, loads the query embedder on this
//! (ordinary-priority) thread, starts the governor, the relay, the classification sync, the
//! watcher and the reconciliation scans, and serves the local API on 127.0.0.1.
//!
//! Shutdown (SIGTERM, SIGINT, revocation, a full restart): the HTTP server stops, the relay
//! says goodbye (close 1000), the watcher stops, the governor lets running jobs finish their
//! transaction and drops the queue, and the last handle on the index is dropped so the vector
//! files are marked clean. Revocation exits with 77 (`relay::client::EXIT_ACCESS_REVOKED`).

use std::path::PathBuf;
use std::sync::atomic::Ordering::SeqCst;
use std::sync::{Arc, Weak};
use std::time::Duration;

use base64::Engine;
use convert::isolate::WorkerCommand;
use relay::classifications::{ClassificationSync, HttpClassifications, RulesTarget};
use relay::client::{RelayClient, RelayParts, RunOutcome, Timing, EXIT_ACCESS_REVOKED};
use relay::clock::{Clock, SystemClock};
use relay::connect::DeviceKey;
use relay::grants::{GrantVerifier, HttpKeySets, NodeIdentity};
use relay::logs::LogBuffer;
use relay::retrieval::{AccessLog, NoAccessLog, Responder, RetrievalPool};

use crate::api::{self, App};
use crate::handler::Handler;
use crate::ingestor::{Ingestor, RECONCILE_EVERY};
use crate::node::{Config, Node};
use crate::nodelog::{self, local, stream, Field, Level};
use crate::paths::{self, Home};

/// How `serve` was asked to run.
#[derive(Debug, Clone)]
pub struct ServeOptions {
    /// The home directory.
    pub home: Home,
    /// `--sources-file`.
    pub sources_file: Option<PathBuf>,
    /// Bind address (loopback only).
    pub host: String,
    /// Port.
    pub port: u16,
    /// `--model-dir`.
    pub model_dir: Option<PathBuf>,
    /// The convert worker (`None`: this binary, `convert-worker`).
    pub worker: Option<WorkerCommand>,
    /// `--secrets-stdin`: the agent hands the secrets over on stdin (crate::keys).
    pub secrets_stdin: bool,
}

/// Loads or creates the admin token file (mode 0600), as `ensure_admin_token`.
pub fn ensure_admin_token(home: &Home) -> std::io::Result<String> {
    let path = home.admin_token();
    if let Ok(t) = std::fs::read_to_string(&path) {
        let t = t.trim().to_string();
        if !t.is_empty() {
            secrets::perms::private_file(&path)?;
            return Ok(t);
        }
    }
    let mut raw = [0u8; 32];
    ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut raw)
        .map_err(|_| std::io::Error::other("no randomness"))?;
    let token = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw);
    // Owner-only from creation (0600; a protected DACL on Windows).
    secrets::perms::write_private(&path, token.as_bytes())?;
    Ok(token)
}

fn is_loopback(host: &str) -> bool {
    matches!(host, "127.0.0.1" | "::1" | "localhost") || host.starts_with("127.")
}

fn info(message: &'static str, fields: &[Field]) {
    nodelog::event(Level::Info, message, fields);
}

fn warn(message: &'static str, fields: &[Field]) {
    nodelog::event(Level::Warn, message, fields);
}

fn error(message: &'static str, fields: &[Field]) {
    nodelog::event(Level::Error, message, fields);
}

/// The convert worker: this binary in worker mode.
pub fn self_worker() -> Option<WorkerCommand> {
    std::env::current_exe().ok().map(|program| WorkerCommand {
        program,
        args: vec!["convert-worker".into()],
        env: Vec::new(),
    })
}

/// Runs the node until it is told to stop; returns the exit code.
pub fn run(o: ServeOptions) -> i32 {
    // The one buffer the relay streams from, and the `tracing` subscriber that feeds it.
    let logs = Arc::new(LogBuffer::default());
    nodelog::install(logs.clone());
    if !is_loopback(&o.host) {
        error(
            "refusing to bind a non-loopback address: the local API is for this computer only (use 127.0.0.1)",
            &[local("host", &o.host)],
        );
        return 2;
    }
    let model_dir = match paths::model_dir(o.model_dir.as_deref(), &o.home) {
        Ok(d) => d,
        Err(e) => {
            error("no embedding model directory", &[local("error", e)]);
            return 1;
        }
    };
    // Before any secret is in memory: no core dumps (secrets::harden).
    let hardened = secrets::harden::no_core_dumps();
    let keys = match crate::keys::obtain(o.secrets_stdin) {
        Ok(k) => k,
        Err(e) => {
            error("storage key unavailable", &[local("error", e)]);
            return 1;
        }
    };
    info(
        "at rest: encrypted",
        &[
            stream("key_store", keys.key_store),
            stream("from_agent", keys.from_agent),
            stream("core_dumps_off", hardened.core_limit_zero),
        ],
    );
    if keys.key_store == "file" {
        warn("the storage key is in the headless key file, which does not protect a stolen disk", &[]);
    }
    let settings = governor::Settings::default();
    let budget = governor::Budget::detect(&settings.budget);
    let cfg = Config {
        home: o.home.clone(),
        model_dir,
        worker: o.worker.clone().or_else(self_worker),
        query_threads: budget.query_threads,
        tabular: true,
        sources_file: o.sources_file.clone(),
        key: Some(keys.storage.clone()),
    };
    let device_key = match &keys.device_key {
        Some(raw) => DeviceKey::from_encoded(raw).ok().map(Arc::new),
        // The agent always hands the key over with the secrets; without it, nothing in the
        // environment is used. By hand (no --secrets-stdin), SWARM_DEVICE_KEY as before.
        None if keys.from_agent => None,
        None => DeviceKey::from_environment().ok().map(Arc::new),
    };
    let at_rest = crate::api::AtRest { key_store: keys.key_store, from_agent: keys.from_agent };
    // The access log's and the Drive state's keys are derived from the storage key; the copy
    // goes to `serve` and is dropped once both are made.
    let access_key = keys.storage.clone();
    drop(keys);
    let node = match Node::open(cfg) {
        Ok(n) => Arc::new(n),
        Err(e) => {
            error("the node did not open", &[local("error", e)]);
            return 1;
        }
    };
    info("embedding model loaded", &[stream("model", &node.identity)]);
    let token = match ensure_admin_token(&o.home) {
        Ok(t) => t,
        Err(e) => {
            error("admin token unavailable", &[local("error", e)]);
            return 1;
        }
    };
    let rt = match tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build() {
        Ok(rt) => rt,
        Err(e) => {
            error("async runtime did not start", &[local("error", e)]);
            return 1;
        }
    };
    let ingest = Ingestor::start(node.clone(), settings, true);
    let code = rt.block_on(serve(node.clone(), ingest.clone(), token, o, device_key, at_rest, access_key, logs));
    // Running jobs finish their transaction; queued ones are dropped (the next scan finds
    // them again).
    node.stopping.store(true, SeqCst);
    ingest.stop_watcher();
    let report = ingest.gov.shutdown();
    info("stopped ingestion", &[stream("queued_jobs_dropped", report.discarded)]);
    drop(ingest);
    rt.shutdown_timeout(Duration::from_secs(5));
    node.release_ingest_embedder();
    close(node);
    code
}

/// Drops the last handle on the node so the index closes cleanly (the vector files' clean
/// flag). Waits briefly for threads that still hold one.
pub fn close(node: Arc<Node>) {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while Arc::strong_count(&node) > 1 && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    if Arc::strong_count(&node) > 1 {
        warn("the index is still in use at exit; it will be checked at the next start", &[]);
    }
    drop(node);
}

async fn wait_for_signal() -> &'static str {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let mut term = match signal(SignalKind::terminate()) {
            Ok(s) => s,
            Err(_) => {
                let _ = tokio::signal::ctrl_c().await;
                return "interrupt";
            }
        };
        tokio::select! {
            _ = term.recv() => "SIGTERM",
            _ = tokio::signal::ctrl_c() => "SIGINT",
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
        "interrupt"
    }
}

#[allow(clippy::too_many_arguments)]
async fn serve(
    node: Arc<Node>,
    ingest: Arc<Ingestor>,
    token: String,
    o: ServeOptions,
    device_key: Option<Arc<DeviceKey>>,
    at_rest: crate::api::AtRest,
    access_key: secrets::StoreKey,
    logs: Arc<LogBuffer>,
) -> i32 {
    let clock: Arc<dyn Clock> = SystemClock::shared();
    let server_url = std::env::var("SWARM_SERVER_URL").ok().filter(|s| !s.is_empty());
    let identity = NodeIdentity::from_environment();

    // Classification sync: needs the server and the device key.
    let sync = match (&server_url, &device_key) {
        (Some(url), Some(key)) => match HttpClassifications::new(url, key.clone(), clock.clone()) {
            Ok(api) => {
                let target: Arc<dyn RulesTarget> = node.rules.clone();
                Some(Arc::new(ClassificationSync::new(node.home.base.clone(), target, Arc::new(api), clock.clone())))
            }
            Err(e) => {
                warn("classification sync unavailable", &[local("error", e)]);
                None
            }
        },
        _ => None,
    };
    if let Some(s) = &sync {
        node.rules.attach_sync(s.clone());
        let weak: Weak<Ingestor> = Arc::downgrade(&ingest);
        let s2 = Arc::downgrade(s);
        node.rules.set_retag_hook(Arc::new(move || {
            let Some(ing) = weak.upgrade() else { return false };
            let s3 = s2.clone();
            ing.retag(Arc::new(move || {
                if let Some(s) = s3.upgrade() {
                    s.retag_drained();
                }
            }))
        }));
    }

    // Retrieval.
    let weak: Weak<Ingestor> = Arc::downgrade(&ingest);
    let stale_hook: crate::handler::StaleHook = Arc::new(move |files: Vec<index::FileId>| {
        let Some(ing) = weak.upgrade() else { return };
        requeue_stale(&ing, files);
    });
    let weak: Weak<Ingestor> = Arc::downgrade(&ingest);
    let tabular_stale: crate::handler::TabularStaleHook = Arc::new(move |files: Vec<(i64, String)>| {
        let Some(ing) = weak.upgrade() else { return };
        requeue_tabular_stale(&ing, files);
    });
    let weak: Weak<Ingestor> = Arc::downgrade(&ingest);
    let queried: crate::handler::QueriedHook = Arc::new(move |files: Vec<index::FileId>| {
        if let Some(ing) = weak.upgrade() {
            ing.note_queried(files);
        }
    });
    // Results leave the node through the relay: named relative to their source root (RFC 0002 §10).
    let handler = Arc::new(
        Handler::new(node.clone(), Some(stale_hook))
            .with_tabular_stale(tabular_stale)
            .with_queried(queried)
            .with_relative_sources(),
    );
    let access: Arc<dyn AccessLog> = match crate::access::FileAccessLog::open(&node.home.access_log(), &access_key) {
        Ok(a) => Arc::new(a),
        Err(e) => {
            warn("access log unavailable; retrievals are not recorded", &[local("error", e)]);
            Arc::new(NoAccessLog)
        }
    };
    // Google Drive's sync state (file ids, names, hashes) is sealed under its own derived key.
    let drive_cipher = gdrive::Aead::for_storage(&access_key);
    drop(access_key);
    let verifier = match (&server_url, identity) {
        (Some(url), Some(id)) => match HttpKeySets::new(url, &id.org_id) {
            Ok(keys) => Some(Arc::new(GrantVerifier::new(id, Arc::new(keys), clock.clone()))),
            Err(e) => {
                warn("grant key sets unavailable", &[local("error", e)]);
                None
            }
        },
        _ => None,
    };
    let relay = match &server_url {
        Some(url) => {
            let pool = RetrievalPool::new(4, 8, Duration::from_secs(25)).unwrap_or_else(unreachable_pool);
            let responder = Arc::new(Responder::new(verifier.clone(), pool, handler.clone(), access, clock.clone()));
            Some(RelayClient::new(RelayParts {
                server_url: url.clone(),
                node_name: std::env::var("SWARM_NODE_NAME").unwrap_or_else(|_| "node".into()),
                device_key: device_key.clone(),
                responder,
                sync: sync.clone(),
                profile: Some(Arc::new(crate::profile::Profile::new(node.clone()))),
                // The owner's switches (egress.json, loaded by Node::open), live.
                controls: node.egress.clone(),
                logs: logs.clone(),
                clock: clock.clone(),
                timing: Timing::default(),
            }))
        }
        None => {
            info("no SWARM_SERVER_URL: serving the local API only", &[]);
            None
        }
    };
    let relay_task = relay.as_ref().map(|r| {
        let r = r.clone();
        tokio::spawn(async move { r.run().await })
    });

    // Rules before reading: a first boot pulls the classifications (at most 20 s) so files are
    // not indexed at the fail-closed default only to be retagged at once.
    let mut background = Vec::new();
    if let Some(s) = &sync {
        let s2 = s.clone();
        let pulled = tokio::time::timeout(Duration::from_secs(25), async move { s2.boot_pull().await }).await;
        if matches!(pulled, Ok(true)) {
            info("classifications synced", &[]);
        } else {
            warn("classifications not synced; uncovered files stay at the fail-closed default until they are", &[]);
        }
        let ing = Arc::downgrade(&ingest);
        background = s.spawn_background(Arc::new(move || ing.upgrade().is_some_and(|i| !i.idle())));
    }

    // Google Drive: only with a server and a device key (the same ones the classification
    // sync uses). Started after the classifications are pulled, so Drive files are not
    // indexed at the fail-closed default only to be retagged.
    if let (Some(url), Some(key)) = (&server_url, &device_key) {
        match gdrive::HttpCloud::new(url, key.clone(), clock.clone()) {
            Ok(cloud) => {
                let cfg = gdrive::Config::new(node.home.gdrive_state());
                // The sync's lines name no file and no token; they stay on this computer all the same.
                let drive_log: gdrive::Log = Arc::new(|m: &str| info("google drive sync", &[local("event", m)]));
                crate::drive::start_syncer(
                    &ingest,
                    cfg,
                    Arc::new(cloud),
                    Box::new(drive_cipher),
                    clock.clone(),
                    drive_log,
                );
            }
            Err(e) => warn("google drive sync unavailable", &[local("error", e)]),
        }
    }

    if let Err(e) = ingest.start_watcher() {
        warn("file watcher unavailable; changes are found by the periodic scan only", &[local("error", e)]);
    }
    ingest.reconcile_all();
    let periodic = {
        let weak = Arc::downgrade(&ingest);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(RECONCILE_EVERY).await;
                let Some(ing) = weak.upgrade() else { return };
                if ing.idle() {
                    ing.reconcile_all();
                }
            }
        })
    };

    let app = App::new(node.clone(), ingest.clone(), token, relay.clone(), verifier, at_rest);
    let addr = format!("{}:{}", o.host, o.port);
    let listener = match tokio::net::TcpListener::bind(&addr).await {
        Ok(l) => l,
        Err(e) => {
            error("cannot listen on the local API address", &[local("addr", &addr), local("error", e)]);
            return 1;
        }
    };
    let state_file = node.home.base.join("serve.json");
    let _ = secrets::perms::write_private(
        &state_file,
        serde_json::json!({ "port": o.port, "pid": std::process::id() }).to_string().as_bytes(),
    );
    info("listening", &[stream("port", o.port)]);
    // Everything is up: the point `watch_start` shows as the node being ready.
    nodelog::ready();
    let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, api::router(app))
            .with_graceful_shutdown(async move {
                let _ = stop_rx.await;
            })
            .await;
    });

    let mut relay_task = relay_task;
    let code = tokio::select! {
        why = wait_for_signal() => {
            info("stopping", &[stream("signal", why)]);
            0
        }
        outcome = async {
            match relay_task.as_mut() {
                Some(t) => t.await.ok(),
                None => std::future::pending().await,
            }
        } => {
            relay_task = None;
            match outcome {
                Some(RunOutcome::AccessRevoked(why)) => {
                    error("access revoked", &[local("reason", why)]);
                    EXIT_ACCESS_REVOKED
                }
                Some(RunOutcome::FullRestart) => {
                    info("full restart requested", &[]);
                    0
                }
                Some(RunOutcome::Deregistered) => {
                    // The rest of the node keeps running until it is stopped.
                    info("deregistered: the relay is closed; the local API keeps running", &[]);
                    info("stopping", &[stream("signal", wait_for_signal().await)]);
                    0
                }
                Some(RunOutcome::Stopped) | None => 0,
            }
        }
    };
    node.stopping.store(true, SeqCst);
    let _ = stop_tx.send(());
    if let Some(r) = &relay {
        r.stop(); // close 1000, waits at most 5 s
    }
    if let Some(t) = relay_task {
        let _ = tokio::time::timeout(Duration::from_secs(6), t).await;
    }
    let _ = tokio::time::timeout(Duration::from_secs(5), server).await;
    periodic.abort();
    for b in background {
        b.abort();
    }
    let _ = std::fs::remove_file(&state_file);
    if let Some(s) = ingest.syncer().cloned() {
        // Before the stores settle: a running Drive job finishes its transaction first.
        let _ = tokio::task::spawn_blocking(move || s.stop()).await;
    }
    if let Err(e) = Ingestor::settle_stores(&node) {
        warn("settling the stores at shutdown failed", &[local("error", e)]);
    }
    code
}

#[allow(clippy::panic)]
fn unreachable_pool() -> RetrievalPool {
    // RetrievalPool::new only refuses zero workers or a zero timeout.
    panic!("retrieval pool with 4 workers and 25 s refused")
}

/// Queues the spreadsheets a SQL query found changed (index source id, relative path).
pub fn requeue_tabular_stale(ing: &Arc<Ingestor>, files: Vec<(i64, String)>) {
    let Ok(reader) = ing.node.index.reader() else { return };
    for (sid, rel) in files {
        let Ok(Some(root)) = reader.source_root(sid) else { continue };
        let abs = std::path::Path::new(&root).join(&rel);
        if let Some((source, rel)) = ing.node.registry.locate(&abs) {
            // Forced: a file can change without its size and mtime changing (caught by the hash).
            ing.submit(&source, &rel, true, governor::Priority::High, false);
        } else if let Some(rel) = drive_rel(ing, &root, &rel) {
            requeue_drive(ing, rel);
        }
    }
}

/// Queues the files a search found stale for re-examination.
pub fn requeue_stale(ing: &Arc<Ingestor>, files: Vec<index::FileId>) {
    let Ok(reader) = ing.node.index.reader() else { return };
    for id in files {
        let Ok(Some(f)) = reader.file(id) else { continue };
        let Ok(Some(root)) = reader.source_root(f.source_id) else { continue };
        let abs = std::path::Path::new(&root).join(&f.rel_path);
        if let Some((source, rel)) = ing.node.registry.locate(&abs) {
            ing.submit(&source, &rel, false, governor::Priority::High, false);
        } else if let Some(rel) = drive_rel(ing, &root, &f.rel_path) {
            requeue_drive(ing, rel);
        }
    }
}

/// `rel` if it is under the Google Drive root (which is not in the sources registry).
fn drive_rel(ing: &Ingestor, root: &str, rel: &str) -> Option<String> {
    (root == paths::key_of(&ing.node.home.gdrive_root())).then(|| rel.to_string())
}

/// Asks the Drive sync to fetch and index `rel` again (a stale Drive file has no copy on disk).
fn requeue_drive(ing: &Ingestor, rel: String) {
    if let Some(s) = ing.syncer() {
        s.reexamine(vec![rel], None);
    }
}
