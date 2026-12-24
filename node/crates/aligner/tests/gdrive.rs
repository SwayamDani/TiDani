//! Google Drive end to end with the vendored tiny model and the real convert worker: a fake
//! cloud (127.0.0.1) serves the two node endpoints, the sync fetches the files into a private
//! staging directory, the pipeline indexes them, and nothing of them stays on disk.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, missing_docs)]

use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use aligner::api::{self, App, AtRest};
use aligner::ingestor::Ingestor;
use aligner::node::{Config, Node};
use aligner::paths::{key_of, Home};
use base64::Engine;
use relay::clearance::Clearance;
use relay::clock::SystemClock;
use relay::connect::DeviceKey;
use serde_json::{json, Value};
use tabular::sql::{CellValue, QueryOptions};

const SEED: [u8; 32] = [7; 32];
const MARK_CONTENT: &str = "LOGMARKERCONTENT";
const MARK_NAME: &str = "LOGMARKERNAME";

fn tiny_model() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../embed/testdata/tiny")
}

fn worker() -> convert::isolate::WorkerCommand {
    convert::isolate::WorkerCommand {
        program: PathBuf::from(env!("CARGO_BIN_EXE_aligner")),
        args: vec!["convert-worker".into()],
        env: Vec::new(),
    }
}

fn open(home: &Path) -> Arc<Node> {
    Arc::new(
        Node::open(Config {
            home: Home::at(home),
            model_dir: tiny_model(),
            worker: Some(worker()),
            query_threads: 1,
            tabular: true,
            sources_file: None,
            key: Some(secrets::StoreKey::from_bytes([42; 32])),
        })
        .unwrap(),
    )
}

// ---- the fake cloud --------------------------------------------------------------------------

#[derive(Default)]
struct CloudState {
    listed: Vec<Value>,
    content: HashMap<String, (String, Vec<u8>)>,
    jtis: HashSet<String>,
    rejected: usize,
    exports: Vec<String>,
}

struct Cloud {
    url: String,
    state: Arc<Mutex<CloudState>>,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Cloud {
    fn start(public_key: Vec<u8>) -> Cloud {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let state = Arc::new(Mutex::new(CloudState::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let (st, sp) = (state.clone(), stop.clone());
        let thread = std::thread::spawn(move || {
            while !sp.load(SeqCst) {
                match listener.accept() {
                    Ok((mut s, _)) => {
                        s.set_nonblocking(false).unwrap();
                        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                        let _ = handle(&mut s, &st, &public_key);
                    }
                    Err(_) => std::thread::sleep(Duration::from_millis(5)),
                }
            }
        });
        Cloud { url, state, stop, thread: Some(thread) }
    }

    /// Lists a file (replacing one with the same id) and sets what its export returns.
    fn put(&self, id: &str, name: &str, mime: &str, content_type: &str, body: &[u8]) {
        let mut s = self.state.lock().unwrap();
        s.listed.retain(|f| f["id"] != id);
        s.listed.push(json!({ "id": id, "name": name, "mimeType": mime }));
        s.content.insert(id.to_string(), (content_type.to_string(), body.to_vec()));
    }

    fn unlist(&self, id: &str) {
        self.state.lock().unwrap().listed.retain(|f| f["id"] != id);
    }

    fn unlist_all(&self) {
        self.state.lock().unwrap().listed.clear();
    }

    fn exports(&self) -> Vec<String> {
        self.state.lock().unwrap().exports.clone()
    }
}

impl Drop for Cloud {
    fn drop(&mut self) {
        self.stop.store(true, SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn respond(s: &mut std::net::TcpStream, status: u16, content_type: &str, body: &[u8]) -> std::io::Result<()> {
    write!(
        s,
        "HTTP/1.1 {status} X\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )?;
    s.write_all(body)
}

fn detail(s: &mut std::net::TcpStream, status: u16, msg: &str) -> std::io::Result<()> {
    respond(s, status, "application/json", json!({ "detail": msg }).to_string().as_bytes())
}

/// A node API token: Ed25519 over `header.claims`, audience `swarm-node-api`, unexpired and
/// with a `jti` never seen before.
fn token_ok(state: &mut CloudState, header: &str, public_key: &[u8]) -> bool {
    let Some(token) = header.strip_prefix("Bearer ") else { return false };
    let parts: Vec<&str> = token.split('.').collect();
    if parts.len() != 3 {
        return false;
    }
    let b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let Ok(sig) = b64.decode(parts[2]) else { return false };
    let signed = format!("{}.{}", parts[0], parts[1]);
    if ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, public_key)
        .verify(signed.as_bytes(), &sig)
        .is_err()
    {
        return false;
    }
    let Ok(claims) = b64.decode(parts[1]) else { return false };
    let Ok(c) = serde_json::from_slice::<Value>(&claims) else { return false };
    let now = SystemClock::shared().unix() as i64;
    c["aud"] == "swarm-node-api"
        && c["exp"].as_i64().unwrap_or(0) > now
        && state.jtis.insert(c["jti"].as_str().unwrap_or("").to_string())
}

fn handle(s: &mut std::net::TcpStream, st: &Arc<Mutex<CloudState>>, public_key: &[u8]) -> std::io::Result<()> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 1024];
    while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
        let n = s.read(&mut chunk)?;
        if n == 0 {
            return Ok(());
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    let text = String::from_utf8_lossy(&buf).to_string();
    let mut lines = text.lines();
    let request = lines.next().unwrap_or("").to_string();
    let auth = lines
        .find_map(|l| l.strip_prefix("authorization: ").or_else(|| l.strip_prefix("Authorization: ")))
        .unwrap_or("")
        .trim()
        .to_string();
    let path = request.split(' ').nth(1).unwrap_or("").split('?').next().unwrap_or("").to_string();
    let mut state = st.lock().unwrap();
    if !token_ok(&mut state, &auth, public_key) {
        state.rejected += 1;
        return detail(s, 403, "Node token required");
    }
    if path == "/connectors/gdrive/oauth/synced" {
        let body = Value::Array(state.listed.clone()).to_string();
        return respond(s, 200, "application/json", body.as_bytes());
    }
    if let Some(id) = path.strip_prefix("/connectors/gdrive/oauth/files/").and_then(|p| p.strip_suffix("/export")) {
        state.exports.push(id.to_string());
        return match state.content.get(id).cloned() {
            Some((ct, body)) => respond(s, 200, &ct, &body),
            None => detail(s, 502, "Drive export failed"),
        };
    }
    detail(s, 404, "not found")
}

// ---- the node ----------------------------------------------------------------------------------

struct Rig {
    _dir: tempfile::TempDir,
    home: PathBuf,
    root: PathBuf,
    node: Arc<Node>,
    ing: Arc<Ingestor>,
    cloud: Cloud,
    syncer: Arc<gdrive::Syncer>,
    logs: Arc<Mutex<Vec<String>>>,
}

/// Short poll and back-off settings, so the tests do not wait on the real ones.
fn drive_config(home: &Path) -> gdrive::Config {
    let mut cfg = gdrive::Config::new(Home::at(home).gdrive_state());
    cfg.poll = Duration::from_secs(3600);
    cfg.backoff_base = Duration::from_millis(50);
    cfg.backoff_max = Duration::from_millis(500);
    cfg
}

impl Rig {
    /// Runs one pass to the end: triggers, then waits for the sync and the ingestion to go idle.
    fn sync(&self, force: bool) {
        self.syncer.trigger(gdrive::Trigger { recheck_all: true, force });
        std::thread::sleep(Duration::from_millis(150));
        for _ in 0..600 {
            if self.syncer.wait_idle(Duration::from_millis(500)) && self.ing.wait_idle(Duration::from_millis(500)) {
                // A job may have been submitted between the two checks; look again.
                std::thread::sleep(Duration::from_millis(100));
                if self.syncer.wait_idle(Duration::from_millis(500)) && self.ing.wait_idle(Duration::from_millis(500)) {
                    return;
                }
            }
        }
        panic!("the Drive sync did not finish: {:?}", self.syncer.status().state);
    }

    fn found(&self, query: &str, level: &str, needle: &str) -> Vec<String> {
        let v = aligner::cli::local_search(
            &self.node,
            query,
            Clearance::parse(level).unwrap(),
            10,
            Some("keyword"),
            Some("text,code"),
            false,
        )
        .unwrap();
        let mut out: Vec<String> = v["results"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|r| r["text"].as_str().unwrap().contains(needle))
            .map(|r| r["source"].as_str().unwrap().to_string())
            .collect();
        out.sort();
        out.dedup();
        out
    }

    fn ledger(&self) -> Vec<(String, &'static str, Option<String>)> {
        let r = self.node.index.reader().unwrap();
        let mut out: Vec<_> = r
            .ledger_page(None, 0, 1000)
            .unwrap()
            .into_iter()
            .map(|f| {
                let s = match f.status {
                    index::Status::Indexed => "indexed",
                    index::Status::Skipped => "skipped",
                    index::Status::Failed => "failed",
                    index::Status::Stale => "stale",
                };
                (f.rel_path, s, f.reason)
            })
            .collect();
        out.sort();
        out
    }

    fn abs(&self, rel: &str) -> String {
        key_of(&self.root.join(rel))
    }

    /// Every regular file under the home, except the stores.
    fn files_outside_stores(&self) -> Vec<PathBuf> {
        let mut out = Vec::new();
        let mut stack = vec![self.home.clone()];
        while let Some(d) = stack.pop() {
            for e in std::fs::read_dir(&d).unwrap().flatten() {
                let p = e.path();
                if p.is_dir() {
                    if p != self.home.join("index") {
                        stack.push(p);
                    }
                } else {
                    out.push(p);
                }
            }
        }
        out
    }

    fn shutdown(self) {
        self.syncer.stop();
        let Rig { node, ing, cloud, syncer, .. } = self;
        drop(syncer);
        ing.gov.shutdown();
        drop(ing);
        node.release_ingest_embedder();
        aligner::serve::close(node);
        drop(cloud);
    }
}

fn eventually(what: &str, mut f: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while Instant::now() < deadline {
        if f() {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    panic!("timed out: {what}");
}

fn docx_fixture() -> Vec<u8> {
    std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("../convert/tests/fixtures/rich.docx")).unwrap()
}

#[test]
fn drive_files_are_indexed_found_followed_and_leave_nothing_behind() {
    // The classification rule needs the root's real path, which is in the temp dir: build the
    // rig in two steps (the rules are read when the node opens).
    let rules_for = |home_marker: &Path| {
        let root = key_of(&Home::at(home_marker).gdrive_root());
        json!({ format!("{root}/vault1/"): "C" })
    };
    let r = rig_with_rules(rules_for);
    let cloud = &r.cloud;

    cloud.put(
        "doc1",
        &format!("Quarterly plan {MARK_NAME}"),
        "application/vnd.google-apps.document",
        "text/plain",
        format!("The harbour code word is zebrafinch. {MARK_CONTENT}\n").as_bytes(),
    );
    cloud.put(
        "sheet1",
        "Budget",
        "application/vnd.google-apps.spreadsheet",
        "text/csv",
        b"region,spend\nnorth,10\nsouth wombatrow,20\n",
    );
    cloud.put(
        "slides1",
        "Ferry deck",
        "application/vnd.google-apps.presentation",
        "text/plain",
        b"The ferry leaves at pelicandawn.\n",
    );
    cloud.put(
        "docx1",
        "Contract.docx",
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "application/octet-stream",
        &docx_fixture(),
    );
    cloud.put("folder1", "Some folder", "application/vnd.google-apps.folder", "text/plain", b"");
    cloud.put(
        "vault1",
        "Vault notes",
        "application/vnd.google-apps.document",
        "text/plain",
        b"The vault combination is quokkaseven.\n",
    );

    // The local API before and after the sync exists: the app is built over this ingestor, whose
    // syncer is attached already (see `unconfigured_node_answers_not_configured`).
    r.sync(false);

    let l = r.ledger();
    let rels: Vec<&str> = l.iter().map(|(p, _, _)| p.as_str()).collect();
    for want in
        ["doc1/", "sheet1/Budget.csv", "slides1/Ferry deck.txt", "docx1/Contract.docx", "vault1/Vault notes.txt"]
    {
        assert!(rels.iter().any(|p| p.starts_with(want)), "{want} in {l:?}");
    }
    for (p, s, why) in &l {
        if p.starts_with("folder1") {
            assert_eq!(*s, "skipped", "{l:?}");
            assert!(why.as_deref().unwrap_or("").contains("unsupported_google_type"), "{l:?}");
        } else {
            assert_eq!(*s, "indexed", "{p}: {why:?}");
        }
    }
    assert!(l.iter().any(|(p, _, _)| p.starts_with("folder1")), "a folder is recorded as skipped: {l:?}");

    // Found by search (the Doc through the plain-text path, Slides the same, the docx through the
    // convert worker), under the Drive root.
    let doc_rel = l.iter().find(|(p, _, _)| p.starts_with("doc1/")).unwrap().0.clone();
    // No rule covers these four: they take the most restrictive level (fail closed), even though
    // the node has synced rules, so only the top of the ladder finds them.
    for (q, below) in [("zebrafinch", "A"), ("pelicandawn", "Z"), ("Ostrava", "C"), ("wombatrow", "A")] {
        assert!(r.found(q, below, q).is_empty(), "{q} is not open below the top level");
    }
    assert_eq!(r.found("zebrafinch", "ZZ", "zebrafinch"), vec![r.abs(&doc_rel)]);
    assert_eq!(r.found("pelicandawn", "ZZ", "pelicandawn"), vec![r.abs("slides1/Ferry deck.txt")]);
    assert_eq!(r.found("Ostrava", "ZZ", "Ostrava"), vec![r.abs("docx1/Contract.docx")], "a docx through the worker");
    assert_eq!(r.found("wombatrow", "ZZ", "wombatrow"), vec![r.abs("sheet1/Budget.csv")]);

    // The sheet's rows are in the tabular store and answer after the staged file is gone.
    // Unclassified, so at the top level: not listed to an `A` asker.
    assert!(!r.node.tabular.as_ref().unwrap().tables(0).unwrap().iter().any(|t| t.rel_path == "sheet1/Budget.csv"));
    let top = aligner::levels::to_index(aligner::levels::DRIVE_UNCLASSIFIED_LEVEL);
    let tables = r.node.tabular.as_ref().unwrap().tables(top).unwrap();
    let t = tables.iter().find(|t| t.rel_path == "sheet1/Budget.csv").unwrap_or_else(|| panic!("{tables:?}"));
    let sql = format!("SELECT sum(spend) FROM {}", t.table);
    assert!(r.node.tabular.as_ref().unwrap().query(&sql, &QueryOptions::default()).is_err(), "not queryable at A");
    let rows = r
        .node
        .tabular
        .as_ref()
        .unwrap()
        .query(&sql, &QueryOptions { max_level: top, ..QueryOptions::default() })
        .unwrap()
        .rows;
    assert_eq!(rows, vec![vec![CellValue::Int(30)]]);

    // No staged copy remains: nothing under the Drive root, and no file content anywhere
    // outside the stores (the state file holds names and hashes, never content).
    let leftovers: Vec<PathBuf> = r.files_outside_stores().into_iter().filter(|p| p.starts_with(&r.root)).collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
    for p in r.files_outside_stores() {
        let bytes = std::fs::read(&p).unwrap();
        for needle in [MARK_CONTENT, "zebrafinch", "wombatrow", "pelicandawn", "quokkaseven", "Ostrava"] {
            assert!(!String::from_utf8_lossy(&bytes).contains(needle), "{needle} in {}", p.display());
        }
    }

    // Classification: the vault is C. Below C it is never returned, at C it is.
    let vault = r.abs("vault1/Vault notes.txt");
    assert!(r.found("quokkaseven vault combination", "A", "quokkaseven").is_empty());
    assert!(r.found("quokkaseven vault combination", "B", "quokkaseven").is_empty());
    assert_eq!(r.found("quokkaseven", "C", "quokkaseven"), vec![vault]);

    // The local API: GET /gdrive/status and POST /gdrive/sync.
    api_checks(&r);

    // Edit: the new content is found, the old is not (no change in name or type).
    cloud.put(
        "doc1",
        &format!("Quarterly plan {MARK_NAME}"),
        "application/vnd.google-apps.document",
        "text/plain",
        format!("A new first paragraph. The harbour code word is zebrafinchtwo. {MARK_CONTENT}\n").as_bytes(),
    );
    r.sync(false);
    assert_eq!(r.found("zebrafinchtwo", "ZZ", "zebrafinchtwo"), vec![r.abs(&doc_rel)]);
    assert!(r.found("zebrafinch", "ZZ", "zebrafinch.").is_empty());

    // Rename: the result names the new rel, the old is gone.
    cloud.put(
        "doc1",
        "Renamed plan",
        "application/vnd.google-apps.document",
        "text/plain",
        format!("A new first paragraph. The harbour code word is zebrafinchtwo. {MARK_CONTENT}\n").as_bytes(),
    );
    r.sync(false);
    assert_eq!(r.found("zebrafinchtwo", "ZZ", "zebrafinchtwo"), vec![r.abs("doc1/Renamed plan.txt")]);
    assert!(!r.ledger().iter().any(|(p, _, _)| *p == doc_rel), "{:?}", r.ledger());

    // One file leaves the list: nothing of it is found or kept.
    cloud.unlist("slides1");
    r.sync(false);
    assert!(r.found("pelicandawn", "ZZ", "pelicandawn").is_empty());
    assert!(!r.ledger().iter().any(|(p, _, _)| p.starts_with("slides1")));

    // Unlink: the list is empty; nothing from Drive is found and no ledger rows remain.
    cloud.unlist_all();
    r.sync(false);
    for (q, n) in [
        ("zebrafinchtwo", "zebrafinchtwo"),
        ("Ostrava", "Ostrava"),
        ("wombatrow", "wombatrow"),
        ("quokkaseven", "quokkaseven"),
    ] {
        assert!(r.found(q, "ZZ", n).is_empty(), "{q}");
    }
    assert!(r.ledger().is_empty(), "{:?}", r.ledger());
    assert!(r.node.tabular.as_ref().unwrap().tables(i64::MAX).unwrap().is_empty());
    assert!(r.node.drive_stats.is_empty());

    // Logs carry ids, counts and kinds only: never the planted content or name.
    let logs = r.logs.lock().unwrap().clone();
    for line in &logs {
        for needle in [MARK_CONTENT, MARK_NAME, "zebrafinch", "Quarterly", "Bearer", "eyJ"] {
            assert!(!line.contains(needle), "{needle} in a log line: {line}");
        }
    }
    assert!(!r.cloud.exports().is_empty());
    assert_eq!(r.cloud.state.lock().unwrap().rejected, 0, "every request carried a valid, fresh node token");
    r.shutdown();
}

fn rig_with_rules(rules: impl Fn(&Path) -> Value) -> Rig {
    // The home is created inside `rig`; the rules need its path, so it is chosen here.
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let value = rules(&home);
    let mut r = rig_in(dir, Some(value));
    r.home = home;
    r
}

fn rig_in(dir: tempfile::TempDir, rules: Option<Value>) -> Rig {
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let root = Home::at(&home).gdrive_root();
    if let Some(r) = rules {
        std::fs::write(home.join("security.json"), r.to_string()).unwrap();
        std::fs::write(home.join(".security_version"), "1").unwrap();
    }
    let key = Arc::new(DeviceKey::from_seed(&SEED, "node-1", "org-1").unwrap());
    let public = <ring::signature::Ed25519KeyPair as ring::signature::KeyPair>::public_key(
        &ring::signature::Ed25519KeyPair::from_seed_unchecked(&SEED).unwrap(),
    )
    .as_ref()
    .to_vec();
    let cloud = Cloud::start(public);
    let node = open(&home);
    let ing = Ingestor::start(node.clone(), governor::Settings::default(), false);
    ing.gov.run_now(None);
    let logs = Arc::new(Mutex::new(Vec::new()));
    let sink = logs.clone();
    let log: gdrive::Log = Arc::new(move |m: &str| sink.lock().unwrap().push(m.to_string()));
    let clock = SystemClock::shared();
    let http = gdrive::HttpCloud::new(&cloud.url, key, clock.clone()).unwrap();
    let syncer = aligner::drive::start_syncer(
        &ing,
        drive_config(&home),
        Arc::new(http),
        Box::new(gdrive::Aead::for_storage(&secrets::StoreKey::from_bytes([42; 32]))),
        clock,
        log,
    );
    Rig { _dir: dir, home, root, node, ing, cloud, syncer, logs }
}

/// POST /gdrive/sync and GET /gdrive/status through the local API, over a real socket.
fn api_checks(r: &Rig) {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
    let app = App::new(
        r.node.clone(),
        r.ing.clone(),
        "tok".into(),
        None,
        None,
        AtRest { key_store: "file", from_agent: false },
    );
    let std_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    std_listener.set_nonblocking(true).unwrap();
    let addr = std_listener.local_addr().unwrap();
    let router = api::router(app);
    rt.spawn(async move {
        let l = tokio::net::TcpListener::from_std(std_listener).unwrap();
        let _ = axum::serve(l, router).await;
    });
    let http = reqwest::blocking::Client::new();
    let url = |p: &str| format!("http://{addr}{p}");

    // Admin-token guarded.
    assert_eq!(http.get(url("/gdrive/status")).send().unwrap().status(), 401);
    assert_eq!(http.post(url("/gdrive/sync")).send().unwrap().status(), 401);

    let status: Value = http.get(url("/gdrive/status")).header("x-admin-token", "tok").send().unwrap().json().unwrap();
    assert_eq!(status["configured"], true, "{status}");
    for field in ["state", "files", "indexed", "skipped", "failed", "pending"] {
        assert!(status.get(field).is_some(), "{field} in {status}");
    }
    assert_eq!(status["files"], 6, "{status}");

    let before = r.cloud.exports().len();
    let resp = http.post(url("/gdrive/sync")).header("x-admin-token", "tok").send().unwrap();
    assert_eq!(resp.status(), 202);
    assert_eq!(resp.json::<Value>().unwrap(), json!({ "status": "sync_started" }));
    // recheck_all re-exports every listed file (identical content costs a download, nothing more).
    eventually("the recheck downloads the listed files again", || r.cloud.exports().len() >= before + 5);
    assert!(r.syncer.wait_idle(Duration::from_secs(60)));
    assert!(r.ing.wait_idle(Duration::from_secs(60)));
    rt.shutdown_timeout(Duration::from_secs(2));
}

#[test]
fn a_node_without_a_syncer_says_not_configured() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let node = open(&home);
    let ing = Ingestor::start(node.clone(), governor::Settings::default(), false);
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
    let std_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    std_listener.set_nonblocking(true).unwrap();
    let addr = std_listener.local_addr().unwrap();
    let router = api::router(App::new(
        node.clone(),
        ing.clone(),
        "tok".into(),
        None,
        None,
        AtRest { key_store: "file", from_agent: false },
    ));
    rt.spawn(async move {
        let l = tokio::net::TcpListener::from_std(std_listener).unwrap();
        let _ = axum::serve(l, router).await;
    });
    let http = reqwest::blocking::Client::new();
    let resp = http.post(format!("http://{addr}/gdrive/sync")).header("x-admin-token", "tok").send().unwrap();
    assert_eq!(resp.status(), 202);
    assert_eq!(resp.json::<Value>().unwrap(), json!({ "status": "not_configured" }));
    let status: Value =
        http.get(format!("http://{addr}/gdrive/status")).header("x-admin-token", "tok").send().unwrap().json().unwrap();
    assert_eq!(status["configured"], false);
    rt.shutdown_timeout(Duration::from_secs(2));
    ing.gov.shutdown();
    drop(ing);
    node.release_ingest_embedder();
    aligner::serve::close(node);
}

/// `serve` builds the Drive client inside its tokio runtime. reqwest's blocking builder panics
/// there ("Cannot drop a runtime in a context where blocking is not allowed"), which stopped
/// every node with a server URL and a device key at start (SWA-50).
#[test]
fn the_drive_client_can_be_built_and_dropped_inside_the_async_runtime() {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
    rt.block_on(async {
        let key = Arc::new(DeviceKey::from_seed(&SEED, "node-1", "org-1").unwrap());
        let cloud = gdrive::HttpCloud::new("http://127.0.0.1:9", key, SystemClock::shared()).unwrap();
        drop(cloud);
    });
}
