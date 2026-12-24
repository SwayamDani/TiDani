//! Shared test fixtures: a fake cloud (the Drive endpoints of `cloud/workers/control/src/accounts/
//! drive.ts`, over real HTTP on 127.0.0.1), a fake indexer and a governor-backed `Jobs`.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use gdrive::{
    Aead, Config, DriveStats, HttpCloud, Indexer, IngestResult, Jobs, LedgerOutcome, Log, Stat, StateCipher, Syncer,
    Trigger,
};
use governor::{Budget, Class, FakeClock, FakeSignals, Governor, JobContext, JobSpec, Priority, Sample, Settings};
use relay::clock::SystemClock;
use relay::connect::DeviceKey;
use ring::signature::{Ed25519KeyPair, KeyPair, UnparsedPublicKey, ED25519};

pub const NODE_ID: &str = "6f1c2a9e-3b7d-4e58-9a14-c2d5e8f01b37";
pub const ORG_ID: &str = "a3d94b60-71ce-4f2a-8b05-6e19c7d2f843";
pub const SEED: [u8; 32] = [7; 32];

pub fn device_key() -> Arc<DeviceKey> {
    Arc::new(DeviceKey::from_seed(&SEED, NODE_ID, ORG_ID).unwrap())
}

// ---- the fake cloud -------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct DriveFile {
    pub name: Option<String>,
    pub mime: Option<String>,
    pub content: Vec<u8>,
    pub trashed: bool,
    /// Google lets the export through; `false`: 502 "Drive export failed".
    pub accessible: bool,
    pub modified_time: Option<String>,
    /// In the owner's registered list.
    pub listed: bool,
}

impl DriveFile {
    pub fn new(name: &str, mime: &str, content: &str) -> DriveFile {
        DriveFile {
            name: Some(name.into()),
            mime: Some(mime.into()),
            content: content.as_bytes().to_vec(),
            trashed: false,
            accessible: true,
            modified_time: None,
            listed: true,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub enum Fault {
    /// 429 with an optional Retry-After in seconds.
    RateLimited(Option<u64>),
    /// 503.
    Unavailable,
    /// 502 "Drive export failed".
    DriveFailed,
    /// 502 "Failed to refresh Google token".
    RefreshFailed,
    /// 401 reauth_required.
    Reauth,
    /// 403 "No orchestrator found for user".
    Forbidden,
    /// 404 "No Google Drive connection found".
    NotLinked,
}

#[derive(Debug, Clone)]
pub struct Req {
    pub path: String,
    pub token: String,
    pub at: Instant,
    pub status: u16,
}

#[derive(Default)]
pub struct Drive {
    pub files: BTreeMap<String, DriveFile>,
    /// `false` after an unlink: `synced` is `[]`, exports are 404.
    pub linked: bool,
    pub reauth: bool,
    pub synced_faults: VecDeque<Fault>,
    pub export_faults: VecDeque<Fault>,
    seen_jti: HashSet<String>,
    pub requests: Vec<Req>,
}

impl Drive {
    pub fn exports_of(&self, id: &str) -> usize {
        let path = format!("/connectors/gdrive/oauth/files/{id}/export");
        self.requests.iter().filter(|r| r.path == path).count()
    }
    pub fn export_requests(&self) -> usize {
        self.requests.iter().filter(|r| r.path.ends_with("/export")).count()
    }
    pub fn synced_requests(&self) -> usize {
        self.requests.iter().filter(|r| r.path.ends_with("/synced")).count()
    }
}

pub struct FakeCloud {
    pub addr: SocketAddr,
    pub drive: Arc<Mutex<Drive>>,
    stop: Arc<AtomicBool>,
}

impl FakeCloud {
    pub fn start() -> FakeCloud {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let drive = Arc::new(Mutex::new(Drive { linked: true, ..Drive::default() }));
        let stop = Arc::new(AtomicBool::new(false));
        let (d, s) = (drive.clone(), stop.clone());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                if s.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(stream) = stream else { continue };
                let d = d.clone();
                std::thread::spawn(move || {
                    let _ = handle(stream, &d);
                });
            }
        });
        FakeCloud { addr, drive, stop }
    }

    pub fn url(&self) -> String {
        format!("http://{}", self.addr)
    }

    pub fn with<R>(&self, f: impl FnOnce(&mut Drive) -> R) -> R {
        f(&mut self.drive.lock().unwrap())
    }

    pub fn put(&self, id: &str, file: DriveFile) {
        self.with(|d| {
            d.files.insert(id.into(), file);
        });
    }

    pub fn set_content(&self, id: &str, content: &str) {
        self.with(|d| d.files.get_mut(id).unwrap().content = content.as_bytes().to_vec());
    }

    pub fn exports_of(&self, id: &str) -> usize {
        self.with(|d| d.exports_of(id))
    }

    pub fn export_requests(&self) -> usize {
        self.with(|d| d.export_requests())
    }

    pub fn tokens(&self) -> Vec<String> {
        self.with(|d| d.requests.iter().map(|r| r.token.clone()).collect())
    }
}

impl Drop for FakeCloud {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(self.addr);
    }
}

fn read_request(stream: &mut TcpStream) -> Option<(String, HashMap<String, String>)> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 1024];
    while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
        let n = stream.read(&mut chunk).ok()?;
        if n == 0 || buf.len() > 16 * 1024 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    let text = String::from_utf8_lossy(&buf).to_string();
    let mut lines = text.split("\r\n");
    let first = lines.next()?;
    let mut parts = first.split(' ');
    let (method, path) = (parts.next()?, parts.next()?);
    if method != "GET" {
        return None;
    }
    let headers = lines
        .take_while(|l| !l.is_empty())
        .filter_map(|l| l.split_once(':').map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string())))
        .collect();
    Some((path.to_string(), headers))
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

/// The node-token checks of `verifyApi`: shape, signature, audience, identity, single use.
fn token_ok(token: &str, seen: &mut HashSet<String>) -> bool {
    let parts: Vec<&str> = token.split('.').collect();
    if parts.len() != 3 {
        return false;
    }
    let decoded: Vec<Option<Vec<u8>>> = parts.iter().map(|p| URL_SAFE_NO_PAD.decode(p).ok()).collect();
    let (Some(_header), Some(payload), Some(signature)) = (&decoded[0], &decoded[1], &decoded[2]) else { return false };
    let pair = Ed25519KeyPair::from_seed_unchecked(&SEED).unwrap();
    let key = UnparsedPublicKey::new(&ED25519, pair.public_key().as_ref());
    let input = format!("{}.{}", parts[0], parts[1]);
    if key.verify(input.as_bytes(), signature).is_err() {
        return false;
    }
    let Ok(claims) = serde_json::from_slice::<serde_json::Value>(payload) else { return false };
    let text = |k: &str| claims.get(k).and_then(|v| v.as_str()).map(str::to_string);
    if text("aud").as_deref() != Some("swarm-node-api")
        || text("sub").as_deref() != Some(NODE_ID)
        || text("org").as_deref() != Some(ORG_ID)
    {
        return false;
    }
    match text("jti") {
        Some(jti) if !jti.is_empty() => seen.insert(jti),
        _ => false,
    }
}

fn respond(stream: &mut TcpStream, status: u16, extra: &[(&str, String)], body: &[u8]) {
    let reason = match status {
        200 => "OK",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        429 => "Too Many Requests",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        _ => "Status",
    };
    let mut head = format!("HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n", body.len());
    for (k, v) in extra {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("\r\n");
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body);
    let _ = stream.flush();
}

fn detail(stream: &mut TcpStream, status: u16, text: &str, extra: &[(&str, String)]) -> u16 {
    let mut headers = vec![("Content-Type", "application/json".to_string())];
    headers.extend(extra.iter().cloned());
    respond(stream, status, &headers, serde_json::json!({ "detail": text }).to_string().as_bytes());
    status
}

fn fault(stream: &mut TcpStream, f: Fault) -> u16 {
    match f {
        Fault::RateLimited(after) => {
            let extra: Vec<(&str, String)> = after.map(|s| ("Retry-After", s.to_string())).into_iter().collect();
            respond(stream, 429, &extra, b"rate limited");
            429
        }
        Fault::Unavailable => {
            respond(stream, 503, &[], b"unavailable");
            503
        }
        Fault::DriveFailed => detail(stream, 502, "Drive export failed", &[]),
        Fault::RefreshFailed => detail(stream, 502, "Failed to refresh Google token", &[]),
        Fault::Reauth => detail(stream, 401, "reauth_required", &[]),
        Fault::Forbidden => detail(stream, 403, "No orchestrator found for user", &[]),
        Fault::NotLinked => detail(stream, 404, "No Google Drive connection found", &[]),
    }
}

fn handle(mut stream: TcpStream, drive: &Mutex<Drive>) -> Option<()> {
    let (path, headers) = read_request(&mut stream)?;
    let token = headers.get("authorization").and_then(|v| v.strip_prefix("Bearer ")).unwrap_or("").to_string();
    let mut d = drive.lock().unwrap();
    let status = route(&mut stream, &mut d, &path, &token);
    d.requests.push(Req { path, token, at: Instant::now(), status });
    Some(())
}

fn route(stream: &mut TcpStream, d: &mut Drive, path: &str, token: &str) -> u16 {
    if !token_ok(token, &mut d.seen_jti) {
        return detail(stream, 403, "Node token required", &[]);
    }
    if path == "/connectors/gdrive/oauth/synced" {
        if let Some(f) = d.synced_faults.pop_front() {
            return fault(stream, f);
        }
        let list: Vec<serde_json::Value> = if d.linked {
            d.files
                .iter()
                .filter(|(_, f)| f.listed)
                .map(|(id, f)| {
                    let mut v = serde_json::json!({ "id": id, "name": f.name, "mimeType": f.mime });
                    if let Some(m) = &f.modified_time {
                        v["modifiedTime"] = m.clone().into();
                    }
                    if f.trashed {
                        v["trashed"] = true.into();
                    }
                    v
                })
                .collect()
        } else {
            Vec::new()
        };
        respond(
            stream,
            200,
            &[("Content-Type", "application/json".into())],
            serde_json::to_string(&list).unwrap().as_bytes(),
        );
        return 200;
    }
    let Some(id) = path.strip_prefix("/connectors/gdrive/oauth/files/").and_then(|p| p.strip_suffix("/export")) else {
        return detail(stream, 404, "Not found", &[]);
    };
    let id = percent_decode(id);
    if let Some(f) = d.export_faults.pop_front() {
        return fault(stream, f);
    }
    if !d.linked {
        return fault(stream, Fault::NotLinked);
    }
    if d.reauth {
        return fault(stream, Fault::Reauth);
    }
    match d.files.get(&id) {
        Some(f) if f.accessible => {
            respond(stream, 200, &[("Content-Type", "application/octet-stream".into())], &f.content);
            200
        }
        _ => fault(stream, Fault::DriveFailed),
    }
}

// ---- the fake indexer -----------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Row {
    Indexed,
    Skipped(String),
    Failed(String),
}

#[derive(Default)]
pub struct Idx {
    pub content: BTreeMap<String, Vec<u8>>,
    pub ledger: BTreeMap<String, (Stat, Row)>,
    /// `index <rel>`, `index <rel> force`, `remove <rel>`, `record <rel>` in order.
    pub ops: Vec<String>,
}

pub struct FakeIndexer {
    root: PathBuf,
    pub inner: Mutex<Idx>,
    pub max: Mutex<Option<u64>>,
    /// While set, an ingest whose rel contains this text blocks until `release`.
    pub block: Mutex<Option<String>>,
    pub entered: AtomicBool,
    pub released: AtomicBool,
    pub violations: Mutex<Vec<String>>,
    clock: AtomicI64,
}

impl FakeIndexer {
    pub fn new(root: &Path) -> Arc<FakeIndexer> {
        Arc::new(FakeIndexer {
            root: root.to_path_buf(),
            inner: Mutex::default(),
            max: Mutex::new(None),
            block: Mutex::new(None),
            entered: AtomicBool::new(false),
            released: AtomicBool::new(false),
            violations: Mutex::default(),
            clock: AtomicI64::new(1_000),
        })
    }

    pub fn content(&self, rel: &str) -> Option<String> {
        self.inner.lock().unwrap().content.get(rel).map(|c| String::from_utf8_lossy(c).to_string())
    }

    pub fn rels(&self) -> Vec<String> {
        self.inner.lock().unwrap().content.keys().cloned().collect()
    }

    pub fn row(&self, rel: &str) -> Option<Row> {
        self.inner.lock().unwrap().ledger.get(rel).map(|(_, r)| r.clone())
    }

    pub fn ops(&self) -> Vec<String> {
        self.inner.lock().unwrap().ops.clone()
    }

    pub fn count_ops(&self, prefix: &str) -> usize {
        self.ops().iter().filter(|o| o.starts_with(prefix)).count()
    }

    pub fn violations(&self) -> Vec<String> {
        self.violations.lock().unwrap().clone()
    }

    /// Entries directly under the staging root.
    pub fn staging_leftovers(&self) -> Vec<String> {
        std::fs::read_dir(&self.root)
            .map(|r| r.flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect())
            .unwrap_or_default()
    }
}

impl Indexer for FakeIndexer {
    fn root(&self) -> &Path {
        &self.root
    }

    fn job_key(&self, rel: &str) -> String {
        format!("gdrive:{rel}")
    }

    fn max_bytes(&self, _rel: &str) -> Option<u64> {
        *self.max.lock().unwrap()
    }

    fn ingest(&self, _ctx: &mut JobContext, rel: &str, force: bool) -> IngestResult {
        let path = self.root.join(rel);
        match std::fs::metadata(&path) {
            Ok(m) => {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    if m.permissions().mode() & 0o777 != 0o600 {
                        self.violations
                            .lock()
                            .unwrap()
                            .push(format!("staged file mode {:o}", m.permissions().mode() & 0o777));
                    }
                    let dir = std::fs::metadata(path.parent().unwrap()).unwrap();
                    if dir.permissions().mode() & 0o777 != 0o700 {
                        self.violations.lock().unwrap().push("staging dir not 0700".into());
                    }
                }
                let _ = m;
            }
            Err(_) => {
                self.violations.lock().unwrap().push("staged file missing during ingest".into());
                return IngestResult::Failed("missing".into());
            }
        }
        let blocking = self.block.lock().unwrap().clone();
        if blocking.is_some_and(|b| rel.contains(&b)) {
            self.entered.store(true, Ordering::SeqCst);
            let deadline = Instant::now() + Duration::from_secs(10);
            while !self.released.load(Ordering::SeqCst) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        let content = std::fs::read(&path).unwrap_or_default();
        let stat = Stat { size: content.len() as u64, mtime_ns: self.clock.fetch_add(1, Ordering::SeqCst) };
        let mut i = self.inner.lock().unwrap();
        i.ops.push(if force { format!("index {rel} force") } else { format!("index {rel}") });
        i.content.insert(rel.to_string(), content);
        i.ledger.insert(rel.to_string(), (stat, Row::Indexed));
        IngestResult::Indexed { stat }
    }

    fn record(&self, rel: &str, outcome: LedgerOutcome) {
        let row = match outcome {
            LedgerOutcome::Skipped(r) => Row::Skipped(r),
            LedgerOutcome::Failed(r) => Row::Failed(r),
        };
        let mut i = self.inner.lock().unwrap();
        i.ops.push(format!("record {rel}"));
        i.ledger.insert(rel.to_string(), (Stat { size: 0, mtime_ns: 0 }, row));
    }

    fn remove(&self, rel: &str) {
        let mut i = self.inner.lock().unwrap();
        i.ops.push(format!("remove {rel}"));
        i.content.remove(rel);
        i.ledger.remove(rel);
    }

    fn ledger(&self) -> Vec<(String, Stat)> {
        self.inner.lock().unwrap().ledger.iter().map(|(k, (s, _))| (k.clone(), *s)).collect()
    }
}

// ---- jobs over a real governor --------------------------------------------------------------

pub struct GovJobs(pub Arc<Governor>);

impl GovJobs {
    pub fn new() -> Arc<GovJobs> {
        let budget = Budget {
            physical_cores: 8,
            workers: 2,
            embed_threads: 1,
            boost_workers: 2,
            boost_embed_threads: 1,
            inter_threads: 1,
            query_threads: 1,
        };
        let gov = Governor::builder(Settings::default())
            .signals(Arc::new(FakeSignals::new(Sample::calm())))
            .clock(Arc::new(FakeClock::new()))
            .budget(budget)
            .manual_ticks()
            .lower_priority(false)
            .start();
        Arc::new(GovJobs(Arc::new(gov)))
    }
}

impl Jobs for GovJobs {
    fn submit(&self, key: String, work: governor::Work) -> bool {
        self.0.try_submit(JobSpec::new(Class::IndexFile, key).priority(Priority::Low), work).is_ok()
    }
}

// ---- the rig --------------------------------------------------------------------------------

pub struct Rig {
    pub dir: tempfile::TempDir,
    pub cloud: FakeCloud,
    pub indexer: Arc<FakeIndexer>,
    pub stats: Arc<DriveStats>,
    pub jobs: Arc<GovJobs>,
    pub logs: Arc<Mutex<Vec<String>>>,
}

impl Rig {
    pub fn new() -> Rig {
        let dir = tempfile::tempdir().unwrap();
        let indexer = FakeIndexer::new(&dir.path().join(".gdrive_cache"));
        Rig {
            cloud: FakeCloud::start(),
            indexer,
            stats: DriveStats::new(),
            jobs: GovJobs::new(),
            logs: Arc::default(),
            dir,
        }
    }

    pub fn state_path(&self) -> PathBuf {
        self.dir.path().join("gdrive.state")
    }

    /// Fast test settings: passes only when triggered, millisecond back-offs.
    pub fn config(&self) -> Config {
        let mut c = Config::new(self.state_path());
        c.poll = Duration::from_secs(3600);
        c.recheck_after = Duration::from_secs(3600);
        c.backoff_base = Duration::from_millis(5);
        c.backoff_max = Duration::from_millis(40);
        c.rng = Arc::new(|| 0.99);
        c
    }

    pub fn log(&self) -> Log {
        let logs = self.logs.clone();
        Arc::new(move |line: &str| logs.lock().unwrap().push(line.to_string()))
    }

    pub fn start(&self) -> Arc<Syncer> {
        self.start_with(self.config(), state_cipher())
    }

    pub fn start_with(&self, cfg: Config, cipher: Box<dyn StateCipher>) -> Arc<Syncer> {
        let cloud = HttpCloud::new(&self.cloud.url(), device_key(), SystemClock::shared()).unwrap();
        Syncer::start(
            cfg,
            Arc::new(cloud),
            self.indexer.clone(),
            self.jobs.clone(),
            self.stats.clone(),
            cipher,
            SystemClock::shared(),
            self.log(),
        )
    }

    /// Asks for a pass and waits for the sync to be idle.
    pub fn sync(&self, s: &Syncer, t: Trigger) {
        s.trigger(t);
        assert!(s.wait_idle(Duration::from_secs(20)), "sync did not go idle: {:?}", s.status());
    }

    /// Nothing staged is left, and every staged file seen by the indexer was private.
    pub fn assert_clean(&self) {
        assert_eq!(self.indexer.staging_leftovers(), Vec::<String>::new(), "staging dir not empty");
        assert_eq!(self.indexer.violations(), Vec::<String>::new());
    }

    pub fn all_logs(&self) -> String {
        self.logs.lock().unwrap().join("\n")
    }
}

pub fn wait_until(what: &str, mut f: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline {
        if f() {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("timed out waiting for {what}");
}

pub const DOC: &str = "application/vnd.google-apps.document";
pub const SHEET: &str = "application/vnd.google-apps.spreadsheet";
pub const SLIDES: &str = "application/vnd.google-apps.presentation";
pub const FOLDER: &str = "application/vnd.google-apps.folder";
pub const PDF: &str = "application/pdf";
pub const DOCX: &str = "application/vnd.openxmlformats-officedocument.wordprocessingml.document";

/// The state cipher every rig uses (one fixed key, so a restart reads what the last run wrote).
pub fn state_cipher() -> Box<dyn StateCipher> {
    Box::new(Aead::new([9; 32]))
}
