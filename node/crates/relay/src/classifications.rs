//! Classification sync: pull this node's file classifications from the cloud and apply them.
//! Ported from `aligner/src/security/manifest_sync.py` (and the rule format of
//! `security_manifest.py`, which the sync has to validate before anything is replaced).
//!
//! Classifications are authored in the cloud; the node only reads them, so it cannot
//! declassify its own data. Three delivery paths converge on [`ClassificationSync::apply`]:
//! a pull at boot, a pull when the relay socket announces a newer version
//! (`manifest_version`, on connect and on change), and a version check every six hours.
//! Version comparison makes them idempotent with each other.
//!
//! Every HTTP call carries a fresh API token signed with the device key.
//!
//! **When the cloud is unreachable** the node keeps the rules it applied last (saved in
//! `security.json` and `.security_version` under its base directory) and keeps serving with
//! them: a failed pull changes nothing. A node that has never synced (no saved rules, no
//! pull has succeeded) **fails closed**: [`ClassificationSync::default_level`] is then
//! [`UNSYNCED_LEVEL`] (`ZZ`, the top of the ladder), so a file no rule covers is served to no
//! grant below it. Once rules have been synced, or loaded from a previous sync, a file no
//! rule covers is `A` ([`SYNCED_DEFAULT_LEVEL`]). A deliberate difference from the Python
//! client, which resolved to `A` throughout; README, "Differences from the Python client".
//!
//! Resolving a level for a file or chunk, links, and retagging indexed chunks belong to
//! whoever holds the index: they are behind [`RulesTarget`].

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Map, Value};

use crate::clearance::Clearance;
use crate::clock::Clock;
use crate::connect::{DeviceKey, API_AUDIENCE};
use crate::grants::BoxFuture;

/// The safety-net version check: the socket announces every change, so this is rare.
pub const POLL_INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);
/// How often to check whether the rules that match no file changed.
pub const UNMATCHED_CHECK: Duration = Duration::from_secs(60);
/// While a retag runs, its progress is reported at most this often (seconds).
pub const RETAG_REPORT_SECONDS: f64 = 2.0;
/// The only error text that leaves the node about a retag.
pub const RETAG_FAILED_MESSAGE: &str = "retag failed";
/// The boot pull waits this long before indexing goes on with the saved rules.
pub const BOOT_PULL_TIMEOUT: Duration = Duration::from_secs(20);

/// What a file no rule covers resolves to before rules have ever been synced: the most
/// restrictive level there is.
pub const UNSYNCED_LEVEL: Clearance = Clearance::MAX;
/// What a file no rule covers resolves to once rules have been synced.
pub const SYNCED_DEFAULT_LEVEL: Clearance = Clearance::MIN;

const MANIFEST_FILE: &str = "security.json";
const VERSION_FILE: &str = ".security_version";

/// A rule set that is not valid.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid classifications: {0}")]
pub struct ManifestError(pub String);

fn bad(why: impl Into<String>) -> ManifestError {
    ManifestError(why.into())
}

/// A level as the manifest stores it (`SecurityLevel`): one or two upper-case ASCII letters.
fn security_level(text: &str) -> Result<Clearance, ManifestError> {
    if !(1..=2).contains(&text.len()) || !text.bytes().all(|b| b.is_ascii_uppercase()) {
        return Err(bad(format!("not a level: {text:?}")));
    }
    Clearance::parse(text).map_err(|_| bad("not a level"))
}

/// The manifest's spelling of a path: forward slashes, nothing else changed.
pub fn normalise_key(path: &str) -> String {
    path.replace('\\', "/")
}

/// A folder rule's key: the normalised path with exactly one trailing `/`.
pub fn folder_key(path: &str) -> String {
    format!("{}/", normalise_key(path).trim_end_matches('/'))
}

/// One file's rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileRule {
    /// The whole file at one level.
    Whole(Clearance),
    /// Line ranges `(start, end)`, inclusive and not overlapping, each at a level.
    Ranges(BTreeMap<(u64, u64), Clearance>),
}

/// A validated rule set: whole files, line ranges and folders (keys ending in `/`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Manifest {
    /// File key → rule.
    pub files: BTreeMap<String, FileRule>,
    /// Folder key (with its trailing `/`) → level.
    pub folders: BTreeMap<String, Clearance>,
}

/// A line range key, `"<start>-<end>"` (`LineRange.from_string`): start ≥ 1, end ≥ start.
fn line_range(text: &str) -> Result<(u64, u64), ManifestError> {
    let parts: Vec<&str> = text.split('-').collect();
    let [start, end] = parts[..] else { return Err(bad(format!("invalid range {text:?}"))) };
    let int = |s: &str| {
        let s = s.trim();
        s.strip_prefix('+').unwrap_or(s).parse::<u64>().map_err(|_| bad(format!("invalid range {text:?}")))
    };
    let (start, end) = (int(start)?, int(end)?);
    if start < 1 || end < start {
        return Err(bad(format!("invalid range {text:?}")));
    }
    Ok((start, end))
}

impl Manifest {
    /// `SecurityManifest._parse` plus the overlap check of `reload_from`.
    pub fn parse(data: &Map<String, Value>) -> Result<Self, ManifestError> {
        let mut out = Manifest::default();
        for (raw_key, spec) in data {
            let key = normalise_key(raw_key);
            if key.ends_with('/') {
                let Value::String(level) = spec else { return Err(bad("a folder rule must be a single level")) };
                out.folders.insert(folder_key(&key), security_level(level)?);
            } else if let Value::String(level) = spec {
                out.files.insert(key, FileRule::Whole(security_level(level)?));
            } else {
                let Value::Object(ranges) = spec else { return Err(bad("a rule is a level or line ranges")) };
                let mut parsed = BTreeMap::new();
                for (range, level) in ranges {
                    let Value::String(level) = level else { return Err(bad("a range's level is a string")) };
                    // Two spellings of one range ("1-5", "01-5") overlap each other.
                    if parsed.insert(line_range(range)?, security_level(level)?).is_some() {
                        return Err(bad("overlapping line ranges"));
                    }
                }
                let mut previous_end: Option<u64> = None;
                for &(start, end) in parsed.keys() {
                    if previous_end.is_some_and(|e| start <= e) {
                        return Err(bad("overlapping line ranges"));
                    }
                    previous_end = Some(previous_end.map_or(end, |e| e.max(end)));
                }
                out.files.insert(key, FileRule::Ranges(parsed));
            }
        }
        Ok(out)
    }

    /// The JSON wire form (`as_dict`).
    pub fn to_json(&self) -> Map<String, Value> {
        let mut out = Map::new();
        for (path, rule) in &self.files {
            let value = match rule {
                FileRule::Whole(level) => Value::String(level.level()),
                FileRule::Ranges(ranges) => Value::Object(
                    ranges.iter().map(|((s, e), l)| (format!("{s}-{e}"), Value::String(l.level()))).collect(),
                ),
            };
            out.insert(path.clone(), value);
        }
        for (folder, level) in &self.folders {
            out.insert(folder.clone(), Value::String(level.level()));
        }
        out
    }

    /// How many rules (top-level keys) it holds.
    pub fn len(&self) -> usize {
        self.files.len() + self.folders.len()
    }

    /// Whether it holds no rules.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Python's `int(value)` for the values a rule row can hold: an integer, a float (truncated),
/// a bool, or a string of an integer. Anything else is refused.
fn py_int(value: &Value) -> Option<i64> {
    match value {
        Value::Bool(b) => Some(i64::from(*b)),
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().filter(|f| f.is_finite()).map(|f| f.trunc() as i64)),
        Value::String(s) => {
            let s = s.trim();
            s.strip_prefix('+').unwrap_or(s).parse::<i64>().ok().filter(|_| !s.starts_with("+-"))
        }
        _ => None,
    }
}

/// Python truthiness, for `r.get("line_start") or 0`.
fn falsy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => true,
        Some(Value::Bool(b)) => !b,
        Some(Value::Number(n)) => n.as_f64() == Some(0.0),
        Some(Value::String(s)) => s.is_empty(),
        Some(Value::Array(a)) => a.is_empty(),
        Some(Value::Object(o)) => o.is_empty(),
    }
}

fn line_start(rule: &Map<String, Value>) -> Result<i64, ManifestError> {
    let v = rule.get("line_start");
    if falsy(v) {
        return Ok(0);
    }
    v.and_then(py_int).ok_or_else(|| bad("line_start is not an integer"))
}

fn row_level(rule: &Map<String, Value>) -> Result<String, ManifestError> {
    match rule.get("level") {
        None => Ok("A".to_string()),
        Some(Value::String(s)) => Ok(s.to_ascii_uppercase()),
        Some(_) => Err(bad("level is not a string")),
    }
}

fn stricter(a: &str, b: &str) -> Result<String, ManifestError> {
    Ok(if security_level(b)? > security_level(a)? { b.to_string() } else { a.to_string() })
}

/// `entries_to_manifest`: the cloud's rows (`path`, `path_kind`, `line_start`, `line_end`,
/// `level`) in the manifest's form. Several rules of one kind on one path keep the
/// strictest; line ranges win over a whole-file rule on the same path.
pub fn entries_to_manifest(entries: &[Value]) -> Result<Map<String, Value>, ManifestError> {
    let mut folders: Vec<(String, String)> = Vec::new();
    let mut per_path: Vec<(String, Vec<&Map<String, Value>>)> = Vec::new();
    for entry in entries {
        let Value::Object(e) = entry else { return Err(bad("a rule row is not an object")) };
        let path = match e.get("path") {
            None => String::new(),
            Some(Value::String(s)) => normalise_key(s),
            Some(_) => return Err(bad("path is not a string")),
        };
        if path.is_empty() {
            continue;
        }
        let level = row_level(e)?;
        if e.get("path_kind").and_then(Value::as_str) == Some("prefix") {
            let key = folder_key(&path);
            match folders.iter_mut().find(|(k, _)| *k == key) {
                Some((_, existing)) => *existing = stricter(existing, &level)?,
                None => folders.push((key, level)),
            }
        } else {
            match per_path.iter_mut().find(|(k, _)| *k == path) {
                Some((_, rules)) => rules.push(e),
                None => per_path.push((path, vec![e])),
            }
        }
    }
    let mut manifest: Map<String, Value> = folders.into_iter().map(|(k, l)| (k, Value::String(l))).collect();
    for (path, rules) in per_path {
        let mut whole = Vec::new();
        let mut ranged = Vec::new();
        for r in rules {
            if line_start(r)? == 0 {
                whole.push(r);
            } else {
                ranged.push(r);
            }
        }
        if !ranged.is_empty() {
            let mut ranges = Map::new();
            for r in ranged {
                let end = r.get("line_end").and_then(py_int).ok_or_else(|| bad("line_end is not an integer"))?;
                ranges.insert(format!("{}-{end}", line_start(r)?), Value::String(row_level(r)?));
            }
            manifest.insert(path, Value::Object(ranges));
        } else if let Some((first, rest)) = whole.split_first() {
            let mut level = row_level(first)?;
            for r in rest {
                level = stricter(&level, &row_level(r)?)?;
            }
            manifest.insert(path, Value::String(level));
        }
    }
    Ok(manifest)
}

/// A retag's progress, as reported with the status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetagProgress {
    /// Whether one is running.
    pub in_progress: bool,
    /// Chunks retagged.
    pub done: u64,
    /// Chunks to retag.
    pub total: u64,
    /// Whether the last one failed (its text never leaves the node).
    pub failed: bool,
}

/// The live rules and what follows from changing them: implemented by whoever holds the
/// index (the aligner binary), which resolves levels and retags chunks.
pub trait RulesTarget: Send + Sync {
    /// The rules in force (`SecurityManifest.as_dict`).
    fn current(&self) -> Manifest;
    /// Called before a new version is compared or applied (`set_links` from the link registry).
    fn refresh_links(&self) {}
    /// Replace the rules in force, in place. `rules` is already validated.
    fn replace(&self, rules: &Manifest);
    /// The rules changed from `old` to `new`: queue the retag. True if a retag was queued;
    /// the version then counts as applied only once [`ClassificationSync::retag_drained`] is called.
    fn on_applied(&self, old: &Manifest, new: &Manifest) -> bool;
    /// Whether a retag is queued or running.
    fn retag_active(&self) -> bool;
    /// The rules that match no indexed file, or `None` when that cannot be told now.
    fn unmatched(&self) -> Option<Vec<String>> {
        None
    }
    /// The retag's progress, or `None` if none has started.
    fn retag_progress(&self) -> Option<RetagProgress> {
        None
    }
}

/// The cloud's classification endpoints.
pub trait ClassificationApi: Send + Sync {
    /// `GET /aligner/classifications/version`: the cloud's version, or `None` if unreachable.
    fn fetch_version(&self) -> BoxFuture<'_, Option<i64>>;
    /// `GET /aligner/classifications`: `{"entries": [...], "version": n}`.
    fn fetch(&self) -> BoxFuture<'_, Result<Value, String>>;
    /// `POST /aligner/classifications/status`.
    fn report(&self, body: Value) -> BoxFuture<'_, Result<(), String>>;
}

/// The endpoints over HTTP, each call with a fresh API token.
pub struct HttpClassifications {
    client: reqwest::Client,
    server_url: String,
    key: Arc<DeviceKey>,
    clock: Arc<dyn Clock>,
}

impl std::fmt::Debug for HttpClassifications {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HttpClassifications").field("server_url", &self.server_url).finish()
    }
}

impl HttpClassifications {
    /// The endpoints of the server at `server_url`, signed with `key`.
    pub fn new(server_url: &str, key: Arc<DeviceKey>, clock: Arc<dyn Clock>) -> Result<Self, String> {
        let client = reqwest::Client::builder().build().map_err(|e| e.to_string())?;
        Ok(HttpClassifications { client, server_url: server_url.trim_end_matches('/').to_string(), key, clock })
    }

    fn bearer(&self) -> Result<String, String> {
        self.key.fresh(API_AUDIENCE, self.clock.unix()).map(|t| format!("Bearer {t}")).map_err(|e| e.to_string())
    }

    async fn get(&self, path: &str, timeout: Duration) -> Result<Value, String> {
        let resp = self
            .client
            .get(format!("{}{path}", self.server_url))
            .header("Authorization", self.bearer()?)
            .timeout(timeout)
            .send()
            .await
            .map_err(|e| e.to_string())?
            .error_for_status()
            .map_err(|e| e.to_string())?;
        resp.json::<Value>().await.map_err(|e| e.to_string())
    }
}

impl ClassificationApi for HttpClassifications {
    fn fetch_version(&self) -> BoxFuture<'_, Option<i64>> {
        Box::pin(async move {
            match self.get("/aligner/classifications/version", Duration::from_secs(10)).await {
                Ok(Value::Object(o)) => o.get("version").map_or(Some(0), py_int),
                Ok(_) => None,
                Err(e) => {
                    tracing::debug!(error = %e, "manifest version check failed");
                    None
                }
            }
        })
    }

    fn fetch(&self) -> BoxFuture<'_, Result<Value, String>> {
        Box::pin(self.get("/aligner/classifications", Duration::from_secs(20)))
    }

    fn report(&self, body: Value) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async move {
            self.client
                .post(format!("{}/aligner/classifications/status", self.server_url))
                .header("Authorization", self.bearer()?)
                .timeout(Duration::from_secs(10))
                .json(&body)
                .send()
                .await
                .map_err(|e| e.to_string())?
                .error_for_status()
                .map_err(|e| e.to_string())?;
            Ok(())
        })
    }
}

/// The last applied rules saved on disk, if there is a valid set. Load them into the live
/// rules at startup, before anything is indexed.
pub fn load_persisted(base_dir: &Path) -> Option<Manifest> {
    let text = std::fs::read_to_string(base_dir.join(MANIFEST_FILE)).ok()?;
    match serde_json::from_str::<Value>(&text) {
        Ok(Value::Object(map)) => Manifest::parse(&map).ok(),
        _ => None,
    }
}

/// The version applied on disk, or 0.
pub fn read_applied_version(base_dir: &Path) -> i64 {
    let Ok(text) = std::fs::read_to_string(base_dir.join(VERSION_FILE)) else { return 0 };
    let t = text.trim();
    t.strip_prefix('+').unwrap_or(t).parse().unwrap_or(0)
}

fn write_atomic(path: &Path, content: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    std::fs::write(&tmp, content)?;
    std::fs::rename(&tmp, path)
}

type Report = (i64, Vec<String>, Option<(bool, u64, u64, i64, bool)>);

struct SyncState {
    /// Rules have been synced at least once (or were loaded from a previous sync).
    synced: bool,
    target_version: i64,
    settled_version: i64,
    pending: Option<(Manifest, i64)>,
    unmatched: Vec<String>,
    last_report: Option<Report>,
    last_attempt: f64,
    last_attempt_running: bool,
}

/// Fetches, persists and applies this node's classifications (`ManifestSync`).
pub struct ClassificationSync {
    base_dir: PathBuf,
    target: Arc<dyn RulesTarget>,
    api: Arc<dyn ClassificationApi>,
    clock: Arc<dyn Clock>,
    state: Mutex<SyncState>,
    send_lock: tokio::sync::Mutex<()>,
    report_wanted: tokio::sync::Notify,
    // A report is scheduled: changes until it is sent are folded into it.
    report_scheduled: std::sync::atomic::AtomicBool,
}

impl std::fmt::Debug for ClassificationSync {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClassificationSync")
            .field("base_dir", &self.base_dir)
            .field("applied", &self.applied_version())
            .finish()
    }
}

impl ClassificationSync {
    /// A sync for the rules in `target`, saved under `base_dir`, pulled from `api`.
    pub fn new(
        base_dir: PathBuf,
        target: Arc<dyn RulesTarget>,
        api: Arc<dyn ClassificationApi>,
        clock: Arc<dyn Clock>,
    ) -> Self {
        let version = read_applied_version(&base_dir);
        let synced = version > 0 || load_persisted(&base_dir).is_some();
        ClassificationSync {
            base_dir,
            target,
            api,
            clock,
            state: Mutex::new(SyncState {
                synced,
                target_version: version,
                settled_version: version,
                pending: None,
                unmatched: Vec::new(),
                last_report: None,
                last_attempt: 0.0,
                last_attempt_running: false,
            }),
            send_lock: tokio::sync::Mutex::new(()),
            report_wanted: tokio::sync::Notify::new(),
            report_scheduled: std::sync::atomic::AtomicBool::new(false),
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, SyncState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether rules have been synced at least once, here or in a previous run. While not, the
    /// node is failing closed (see [`Self::default_level`]); the local API can show this.
    pub fn is_synced(&self) -> bool {
        self.state().synced
    }

    /// The level of a file or chunk that no rule covers: [`UNSYNCED_LEVEL`] until the first
    /// sync, [`SYNCED_DEFAULT_LEVEL`] after. The holder of the index resolves with this.
    pub fn default_level(&self) -> Clearance {
        if self.is_synced() {
            SYNCED_DEFAULT_LEVEL
        } else {
            UNSYNCED_LEVEL
        }
    }

    /// The newest version taken in, including one whose retag is still running.
    pub fn applied_version(&self) -> i64 {
        self.state().target_version
    }

    /// The last version fully applied, retag included: what is reported to the cloud.
    pub fn reported_version(&self) -> i64 {
        self.state().settled_version
    }

    /// The rules that matched no file at the last check.
    pub fn unmatched(&self) -> Vec<String> {
        self.state().unmatched.clone()
    }

    /// Progress hook: the retag state changed. Cheap, never blocks.
    pub fn retag_changed(&self) {
        if !self.report_scheduled.swap(true, std::sync::atomic::Ordering::SeqCst) {
            self.report_wanted.notify_one();
        }
    }

    /// The retag finished a run: the target version is now fully applied.
    pub fn retag_drained(&self) {
        {
            let mut st = self.state();
            if !self.target.retag_active() {
                self.persist_pending(&mut st);
                st.settled_version = st.target_version;
            }
        }
        self.retag_changed();
    }

    /// Save the rules and version whose retag has finished. A write that fails is logged and
    /// kept pending, so the next drain tries again.
    fn persist_pending(&self, st: &mut SyncState) {
        let Some((rules, version)) = st.pending.take() else { return };
        let text = serde_json::to_string_pretty(&Value::Object(rules.to_json())).unwrap_or_default();
        let written = write_atomic(&self.base_dir.join(MANIFEST_FILE), &text)
            .and_then(|_| write_atomic(&self.base_dir.join(VERSION_FILE), &version.to_string()));
        if let Err(e) = written {
            tracing::error!(error = %e, "could not save the applied classifications");
            st.pending = Some((rules, version));
        }
    }

    fn note_applied(&self, st: &mut SyncState, version: i64, retag_queued: bool) {
        st.target_version = version;
        if !retag_queued && !self.target.retag_active() {
            st.settled_version = version;
        }
        self.retag_changed();
    }

    fn refresh_unmatched(&self, st: &mut SyncState) {
        if let Some(unmatched) = self.target.unmatched() {
            if !unmatched.is_empty() {
                tracing::warn!(count = unmatched.len(), "classification rule(s) match no file on this node");
            }
            st.unmatched = unmatched;
        }
    }

    /// Apply a rule set. Skipped unless `version` is newer than what is applied (or `force`).
    /// An invalid set is rejected whole and leaves the rules in force untouched.
    /// Returns whether the rules changed.
    pub fn apply(&self, entries: &[Value], version: i64, force: bool) -> bool {
        let current = self.applied_version();
        if !force && version <= current {
            tracing::debug!(version, current, "manifest not newer than applied; skipping");
            return false;
        }
        self.target.refresh_links();
        let new = match entries_to_manifest(entries).and_then(|raw| Manifest::parse(&raw)) {
            Ok(m) => m,
            Err(e) => {
                tracing::error!(version, error = %e, "rejected invalid manifest");
                return false;
            }
        };
        self.state().synced = true;
        let old = self.target.current();
        if new == old && !force {
            // Nothing changed for this node: record the version so it stops re-fetching.
            let mut st = self.state();
            if self.target.retag_active() {
                st.pending = Some((old, version));
            } else if let Err(e) = write_atomic(&self.base_dir.join(VERSION_FILE), &version.to_string()) {
                tracing::error!(error = %e, "could not save the classification version");
            }
            self.note_applied(&mut st, version, false);
            self.refresh_unmatched(&mut st);
            return false;
        }
        self.target.replace(&new);
        let mut st = self.state();
        st.target_version = version;
        tracing::info!(version, rules = new.len(), "applied classification manifest");
        self.refresh_unmatched(&mut st);
        let queued = self.target.on_applied(&old, &new);
        st.pending = Some((new, version));
        if !queued && !self.target.retag_active() {
            self.persist_pending(&mut st);
        }
        self.note_applied(&mut st, version, queued);
        true
    }

    /// Fetch and apply the cloud's classifications. A failure keeps the current ones.
    pub async fn pull(&self, force: bool) -> bool {
        let payload = match self.api.fetch().await {
            Ok(Value::Object(p)) => p,
            Ok(_) => {
                tracing::warn!(
                    "manifest pull answered something other than an object; keeping current classifications"
                );
                return false;
            }
            Err(e) => {
                tracing::warn!(error = %e, "manifest pull failed; keeping current classifications");
                return false;
            }
        };
        let entries = match payload.get("entries") {
            None => Vec::new(),
            Some(Value::Array(a)) => a.clone(),
            Some(_) => {
                tracing::warn!("manifest pull: entries is not a list; keeping current classifications");
                return false;
            }
        };
        let Some(version) = payload.get("version").map_or(Some(0), py_int) else {
            tracing::warn!("manifest pull: version is not an integer; keeping current classifications");
            return false;
        };
        // The cloud answered with a readable set: even if it is not newer, the node has synced.
        self.state().synced = true;
        self.apply(&entries, version, force)
    }

    /// The boot pull: at most [`BOOT_PULL_TIMEOUT`], then indexing goes on with the saved rules.
    pub async fn boot_pull(&self) -> bool {
        match tokio::time::timeout(BOOT_PULL_TIMEOUT, self.pull(false)).await {
            Ok(changed) => changed,
            Err(_) => {
                tracing::warn!("startup: classification pull timed out; indexing with saved rules");
                false
            }
        }
    }

    /// The socket announced `version`: pull if it is newer than what is applied.
    pub async fn announced(&self, version: i64) {
        if version <= self.applied_version() {
            return;
        }
        self.pull(false).await;
    }

    /// Tell the cloud which rules match no file, with the retag's progress, if that changed
    /// since the last report that got through. Returns whether one was sent.
    pub async fn report_unmatched(&self, refresh: bool) -> bool {
        if refresh {
            let mut st = self.state();
            self.refresh_unmatched(&mut st);
        }
        let _sending = self.send_lock.lock().await;
        let progress = self.target.retag_progress();
        let (body, report) = {
            let mut st = self.state();
            let retag = progress.as_ref().map(|p| (p.in_progress, p.done, p.total, st.target_version, p.failed));
            let report: Report = (st.settled_version, st.unmatched.clone(), retag);
            if st.last_report.as_ref() == Some(&report) {
                return false;
            }
            let mut body = json!({"version": report.0, "unmatched": report.1});
            if let Some((in_progress, done, total, target_version, failed)) = retag {
                body["retag"] = json!({"in_progress": in_progress, "done": done, "total": total,
                                       "target_version": target_version,
                                       "last_error": if failed { Some(RETAG_FAILED_MESSAGE) } else { None }});
            }
            st.last_attempt = self.clock.monotonic();
            st.last_attempt_running = retag.is_some_and(|r| r.0);
            (body, report)
        };
        if let Err(e) = self.api.report(body).await {
            tracing::debug!(error = %e, "unmatched-rule report failed, will retry");
            return false;
        }
        self.state().last_report = Some(report);
        true
    }

    /// Run the safety poll, the unmatched-rule check (skipped while `busy()`), and the retag
    /// progress reports, until the returned handles are aborted.
    pub fn spawn_background(
        self: &Arc<Self>,
        busy: Arc<dyn Fn() -> bool + Send + Sync>,
    ) -> Vec<tokio::task::JoinHandle<()>> {
        let poll = {
            let sync = self.clone();
            tokio::spawn(async move {
                loop {
                    tokio::time::sleep(POLL_INTERVAL).await;
                    if let Some(remote) = sync.api.fetch_version().await {
                        if remote > sync.applied_version() {
                            sync.pull(false).await;
                        }
                    }
                }
            })
        };
        let unmatched = {
            let sync = self.clone();
            tokio::spawn(async move {
                loop {
                    tokio::time::sleep(UNMATCHED_CHECK).await;
                    if !busy() {
                        sync.report_unmatched(true).await;
                    }
                }
            })
        };
        let progress = {
            let sync = self.clone();
            tokio::spawn(async move {
                loop {
                    sync.report_wanted.notified().await;
                    let running = sync.target.retag_progress().is_some_and(|p| p.in_progress);
                    let delay = {
                        let st = sync.state();
                        if running && st.last_attempt_running {
                            (st.last_attempt + RETAG_REPORT_SECONDS - sync.clock.monotonic()).max(0.0)
                        } else {
                            0.0
                        }
                    };
                    tokio::time::sleep(Duration::from_secs_f64(delay)).await;
                    sync.report_scheduled.store(false, std::sync::atomic::Ordering::SeqCst);
                    sync.report_unmatched(false).await;
                }
            })
        };
        vec![poll, unmatched, progress]
    }
}

#[cfg(test)]
mod tests;
