//! Background ingestion under the governor (RFC 0002 §5.4, §5.5): file jobs, reconciliation
//! scans, the retag after a rule change, and the file watcher whose events are only hints.
//!
//! A job carries a source id and a relative path, never contents. Jobs are keyed by
//! `"{source}:{path}"`, so a newer event for a path replaces a waiting job and supersedes a
//! running one, and two jobs for one path never run at once.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use governor::{Class, Fail, Governor, JobSpec, Key, LedgerStatus, Priority, Settings};
use index::{Change, Listed, SourceId, Status};

use crate::levels::to_index;
use crate::node::Node;
use crate::paths::key_of;
use crate::pipeline::{self, Done, Params};
use crate::sources::{Kind, Source};

/// How often a reconciliation scan runs besides the one at start.
pub const RECONCILE_EVERY: Duration = Duration::from_secs(600);
/// How long a path must be quiet before its events are acted on.
pub const DEBOUNCE: Duration = Duration::from_millis(500);

/// Counters of the current pass, for `/reindex/status`.
#[derive(Debug, Default)]
pub struct Progress {
    /// Files queued since the pass began.
    pub queued: AtomicU64,
    /// Of those, finished.
    pub finished: AtomicU64,
    /// Chunks written since start.
    pub chunks: AtomicU64,
    /// Scans running now.
    pub scanning: AtomicUsize,
}

/// The ingestion side of a node.
pub struct Ingestor {
    /// The node.
    pub node: Arc<Node>,
    /// The governor that runs every job.
    pub gov: Governor,
    /// Progress counters.
    pub progress: Arc<Progress>,
    params: Params,
    sids: Mutex<HashMap<String, SourceId>>,
    watcher: Mutex<Option<notify::RecommendedWatcher>>,
    events: Mutex<Option<std::sync::mpsc::Sender<Hint>>>,
    /// Set when a file job finished and the stores have not been settled since.
    unsettled: AtomicBool,
    /// The Google Drive sync, when the node is linked to a server (set once at start).
    syncer: OnceLock<Arc<gdrive::Syncer>>,
    /// Files queries returned, waiting for the hot-tier job (see [`crate::hot`]).
    pub(crate) hot_pending: Mutex<std::collections::HashSet<index::FileId>>,
    /// When the idle demotion last ran (unix seconds).
    pub(crate) last_hot_sweep: std::sync::atomic::AtomicI64,
}

impl std::fmt::Debug for Ingestor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Ingestor").finish()
    }
}

/// A watcher hint: re-examine this path (in this order).
#[derive(Debug, Clone)]
enum Hint {
    Path(PathBuf),
}

fn job_key(sid: SourceId, rel: &str) -> String {
    format!("{sid}:{rel}")
}

impl Ingestor {
    /// Starts the governor. `lower_priority` puts its workers in the background class
    /// (`false` only for tests that check thread state).
    pub fn start(node: Arc<Node>, settings: Settings, lower_priority: bool) -> Arc<Ingestor> {
        let progress = Arc::new(Progress::default());
        let observer_node = node.clone();
        let gov = Governor::builder(settings)
            .lower_priority(lower_priority)
            .observer(move |report| {
                // Outcomes the governor imposed (timeout, panic, too large) are recorded here;
                // the job records its own.
                let imposed = matches!(
                    report.outcome,
                    governor::Outcome::Failed(Fail::TimedOut { .. } | Fail::Panicked(_))
                        | governor::Outcome::Skipped(_)
                );
                if !imposed || report.class != Class::IndexFile {
                    return;
                }
                let Some((status, reason)) = report.outcome.ledger() else { return };
                let Some((sid, rel)) = report.key.0.split_once(':') else { return };
                let Ok(sid) = sid.parse::<SourceId>() else { return };
                let outcome = match status {
                    LedgerStatus::Skipped => index::Outcome::Skipped(reason),
                    LedgerStatus::Failed => index::Outcome::Failed(reason),
                };
                let stat = index::FileStat { size: 0, mtime_ns: 0 };
                let _ = observer_node.index.writer().record_outcome(sid, rel, stat, None, &outcome);
            })
            .start();
        let budget = gov.budget();
        let params = Params { embed_threads: budget.embed_threads, ..Params::default() };
        let me = Arc::new(Ingestor {
            node,
            gov,
            progress,
            params,
            sids: Mutex::new(HashMap::new()),
            watcher: Mutex::new(None),
            events: Mutex::new(None),
            unsettled: AtomicBool::new(false),
            syncer: OnceLock::new(),
            hot_pending: Mutex::new(Default::default()),
            // The first idle sweep is one interval after start, not at start (nothing is idle yet).
            last_hot_sweep: std::sync::atomic::AtomicI64::new(crate::hot::now_secs()),
        });
        let weak = Arc::downgrade(&me);
        std::thread::spawn(move || settle_loop(weak));
        me
    }

    /// Folds the stores' write-ahead logs into their files (index WAL truncated, DuckDB
    /// checkpointed). `Ok(false)` if readers kept the index log from being truncated.
    pub fn settle_stores(node: &Node) -> Result<bool, String> {
        let settled = node.index.writer().settle().map_err(|e| e.to_string())?;
        if let Some(t) = &node.tabular {
            t.checkpoint().map_err(|e| e.to_string())?;
        }
        Ok(settled)
    }

    /// Queues a settle job if the queue has gone idle since the last file job finished.
    fn settle_if_idle(self: &Arc<Self>) {
        if !self.unsettled.load(SeqCst) {
            return;
        }
        let s = self.gov.stats();
        if s.queued != 0 || s.running != 0 || self.progress.scanning.load(SeqCst) != 0 {
            return;
        }
        // A weak handle: a queued job must not keep the ingestor (and its governor) alive.
        let weak = Arc::downgrade(self);
        let node = self.node.clone();
        let work: governor::Work = Box::new(move |_ctx| {
            match Ingestor::settle_stores(&node) {
                Ok(true) => {}
                Ok(false) => {
                    if let Some(me) = weak.upgrade() {
                        me.unsettled.store(true, SeqCst);
                    }
                }
                Err(e) => crate::nodelog::event(
                    crate::nodelog::Level::Warn,
                    "settling the stores failed",
                    &[crate::nodelog::local("error", e)],
                ),
            }
            governor::Outcome::Done
        });
        if let Ok(governor::Submitted::Queued) = self.gov.try_submit(JobSpec::new(Class::Compact, "settle"), work) {
            self.unsettled.store(false, SeqCst);
            // Routing upkeep rides on the same idle moment: re-cluster bands whose codebook is
            // stale, rebuild the Bloom filters when due (never while files are being read).
            let node = self.node.clone();
            let weak = Arc::downgrade(self);
            let routing: governor::Work = Box::new(move |_ctx| {
                match node.routing.maintain(&node.index) {
                    // It wrote to the index: the log needs settling again.
                    Ok(true) => {
                        if let Some(me) = weak.upgrade() {
                            me.unsettled.store(true, SeqCst);
                        }
                    }
                    Ok(false) => {}
                    Err(e) => eprintln!("aligner: routing upkeep: {e}"),
                }
                governor::Outcome::Done
            });
            let _ = self.gov.try_submit(JobSpec::new(Class::Compact, "routing"), routing);
        }
    }

    /// The Google Drive sync, if one runs.
    pub fn syncer(&self) -> Option<&Arc<gdrive::Syncer>> {
        self.syncer.get()
    }

    /// Attaches the Google Drive sync (once; a second call is ignored).
    pub fn set_syncer(&self, s: Arc<gdrive::Syncer>) {
        let _ = self.syncer.set(s);
    }

    /// Embedder threads for the job about to start. While the PC is idle and plugged in and
    /// files are waiting (bulk, first indexing), the boosted count; once the owner returns or
    /// power goes to battery, the normal count at once. In the boosted state with nothing
    /// queued the loaded embedder is kept (0), so the last files of a run do not rebuild it.
    pub(crate) fn embed_threads_now(&self) -> usize {
        if !self.gov.boosted() {
            return self.gov.budget().embed_threads;
        }
        if self.gov.stats().queued > 0 {
            self.gov.embed_threads()
        } else {
            0
        }
    }

    /// The settings every file job runs with.
    pub fn params(&self) -> Params {
        self.params
    }

    /// Notes that a job finished a file, so the stores are settled once the queue is idle.
    pub fn mark_unsettled(&self) {
        self.unsettled.store(true, SeqCst);
    }

    /// The index source id of a source's root (created on first use).
    pub fn sid(&self, source: &Source) -> Result<SourceId, String> {
        let root = key_of(&source.root());
        let mut sids = self.sids.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(&s) = sids.get(&root) {
            return Ok(s);
        }
        let s = self.node.index.writer().source(&root).map_err(|e| e.to_string())?;
        sids.insert(root, s);
        Ok(s)
    }

    /// Whether nothing is queued, running or being scanned, and the stores have settled
    /// since the last file job.
    pub fn idle(&self) -> bool {
        let s = self.gov.stats();
        s.queued == 0 && s.running == 0 && self.progress.scanning.load(SeqCst) == 0 && !self.unsettled.load(SeqCst)
    }

    /// Waits until idle (CLI and tests; never from an async task).
    pub fn wait_idle(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if self.idle() {
                // A scan may queue more right after; look twice.
                std::thread::sleep(Duration::from_millis(50));
                if self.idle() {
                    return true;
                }
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        false
    }

    fn work(
        self: &Arc<Self>,
        source: Source,
        sid: SourceId,
        rel: String,
        force: bool,
        on_done: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> governor::Work {
        let me = self.clone();
        // Fires when the work is dropped: after it ran, or unrun (replaced by a newer job for
        // the same path, refused by a full queue, discarded at shutdown).
        let done_guard = OnDrop(on_done);
        Box::new(move |ctx| {
            let _done = done_guard;
            let p = Params { force, embed_threads: me.embed_threads_now(), ..me.params };
            let result = pipeline::examine(&me.node, ctx, &source, sid, &rel, p);
            me.progress.finished.fetch_add(1, SeqCst);
            me.unsettled.store(true, SeqCst);
            match result {
                Ok(Done::Cancelled) => governor::Outcome::Cancelled,
                Ok(Done::Indexed { chunks, .. }) => {
                    me.progress.chunks.fetch_add(chunks as u64, SeqCst);
                    governor::Outcome::Done
                }
                Ok(_) => governor::Outcome::Done,
                Err(pipeline::Failure(reason)) => {
                    let abs = source.root().join(&rel);
                    let _ = pipeline::record_failure(&me.node, sid, &rel, &abs, &reason);
                    governor::Outcome::Done
                }
            }
        })
    }

    /// Queues a re-examination of `rel` under `source`. `blocking` waits for queue space
    /// (scans run on their own thread); otherwise a full queue drops the hint, which the next
    /// scan makes good.
    pub fn submit(self: &Arc<Self>, source: &Source, rel: &str, force: bool, priority: Priority, blocking: bool) {
        self.submit_with(source, rel, force, priority, blocking, None);
    }

    fn submit_with(
        self: &Arc<Self>,
        source: &Source,
        rel: &str,
        force: bool,
        priority: Priority,
        blocking: bool,
        on_done: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> bool {
        let Ok(sid) = self.sid(source) else { return false };
        let spec = JobSpec::new(Class::IndexFile, job_key(sid, rel)).priority(priority).supersede_running();
        let work = self.work(source.clone(), sid, rel.to_string(), force, on_done);
        let r = if blocking { self.gov.submit(spec, work, None) } else { self.gov.try_submit(spec, work) };
        match r {
            Ok(governor::Submitted::Queued) => {
                self.progress.queued.fetch_add(1, SeqCst);
                true
            }
            Ok(governor::Submitted::Coalesced) => true,
            Err(_) => false,
        }
    }

    /// Reconciles every registered source (that is not held) on a thread of its own.
    pub fn reconcile_all(self: &Arc<Self>) -> std::thread::JoinHandle<()> {
        let me = self.clone();
        self.progress.scanning.fetch_add(1, SeqCst);
        std::thread::spawn(move || {
            let held = me.node.held.lock().unwrap_or_else(|e| e.into_inner()).clone();
            for s in me.node.registry.list() {
                if held.contains(&s.id) {
                    continue;
                }
                me.reconcile_one(&s);
            }
            me.progress.scanning.fetch_sub(1, SeqCst);
        })
    }

    /// Reconciles one source on a thread of its own.
    pub fn reconcile_source(self: &Arc<Self>, source: Source) -> std::thread::JoinHandle<()> {
        let me = self.clone();
        self.progress.scanning.fetch_add(1, SeqCst);
        std::thread::spawn(move || {
            me.reconcile_one(&source);
            me.progress.scanning.fetch_sub(1, SeqCst);
        })
    }

    /// Compares one source's directory listing with the ledger (size and mtime only) and
    /// queues what differs: new, changed and gone files (RFC §5.4).
    pub fn reconcile_one(self: &Arc<Self>, source: &Source) {
        let Ok(sid) = self.sid(source) else { return };
        if let Some(only) = source.only_file() {
            self.submit(source, &only, false, Priority::Normal, true);
            return;
        }
        let listing = list_tree(&source.root(), &self.node.ignore);
        let mut todo: Vec<String> = Vec::new();
        let mut gone: Vec<String> = Vec::new();
        let r = self.node.index.reader().and_then(|r| {
            r.reconcile(sid, listing, |c| match c {
                Change::New { rel_path, .. } | Change::Changed { rel_path, .. } => todo.push(rel_path),
                Change::Gone { rel_path, .. } => gone.push(rel_path),
                Change::Unchanged { .. } => {}
            })
        });
        if r.is_err() {
            return;
        }
        // Gone files only once the new ones are done, so a move made while the node was
        // stopped is found as one (the new path takes the old row) instead of a delete and a
        // re-embed; with two workers they would otherwise race.
        let waiter = Waiter::default();
        for rel in todo {
            self.submit_with(source, &rel, false, Priority::Normal, true, Some(waiter.hook()));
        }
        waiter.wait(Duration::from_secs(600));
        for rel in gone {
            self.submit(source, &rel, false, Priority::Normal, true);
        }
        if let Ok(mut lc) = self.node.last_completed.write() {
            *lc = Some(now_rfc3339());
        }
    }

    /// Removes everything indexed under a source that is no longer registered.
    pub fn forget_source(self: &Arc<Self>, source: &Source) {
        let Ok(sid) = self.sid(source) else { return };
        let only = source.only_file();
        let mut after = 0;
        loop {
            let Ok(page) = self.node.index.reader().and_then(|r| r.ledger_page(None, after, 500)) else { return };
            let Some(last) = page.last().map(|f| f.file_id) else { break };
            for f in page {
                if f.source_id == sid && only.as_ref().is_none_or(|o| *o == f.rel_path) {
                    let _ = pipeline::remove(&self.node, sid, &f.rel_path);
                }
            }
            after = last;
        }
    }

    /// Re-examines every indexed file whose stored level differs from what the rules give
    /// now (and every file with line-range rules); `true` if anything was queued. Runs the
    /// scan on its own thread; `done` is called once the last queued file has finished.
    pub fn retag(self: &Arc<Self>, done: Arc<dyn Fn() + Send + Sync>) -> bool {
        let node = &self.node;
        let mut todo: Vec<(Source, String)> = Vec::new();
        // Google Drive rows: not in the registry; the sync re-fetches them.
        let drive_root = key_of(&node.home.gdrive_root());
        let mut drive_todo: Vec<String> = Vec::new();
        let sources = node.registry.list();
        let mut by_root: BTreeMap<String, Vec<Source>> = BTreeMap::new();
        for s in sources {
            by_root.entry(key_of(&s.root())).or_default().push(s);
        }
        let Ok(reader) = node.index.reader() else { return false };
        let mut roots: HashMap<SourceId, Option<String>> = HashMap::new();
        let mut after = 0;
        loop {
            let Ok(page) = reader.ledger_page(Some(Status::Indexed), after, 500) else { break };
            let Some(last) = page.last().map(|f| f.file_id) else { break };
            for f in page {
                let root =
                    roots.entry(f.source_id).or_insert_with(|| reader.source_root(f.source_id).ok().flatten()).clone();
                let Some(root) = root else { continue };
                let Some(source) = by_root.get(&root).and_then(|v| {
                    v.iter()
                        .find(|s| s.kind == Kind::Directory || s.only_file().as_deref() == Some(f.rel_path.as_str()))
                }) else {
                    if root == drive_root && self.syncer().is_some() {
                        let levels = node.rules.for_file(&key_of(&Path::new(&root).join(&f.rel_path)));
                        if !levels.ranges.is_empty()
                            || f.level != to_index(levels.lowest())
                            || tabular_level_differs(node, &f, &levels)
                        {
                            drive_todo.push(f.rel_path);
                        }
                    }
                    continue;
                };
                let levels = node.rules.for_file(&key_of(&Path::new(&root).join(&f.rel_path)));
                if !levels.ranges.is_empty()
                    || f.level != to_index(levels.lowest())
                    || tabular_level_differs(node, &f, &levels)
                {
                    todo.push((source.clone(), f.rel_path));
                }
            }
            after = last;
        }
        drop(reader);
        if todo.is_empty() && drive_todo.is_empty() {
            return false;
        }
        let counters = &node.rules.retag;
        counters.total.store((todo.len() + drive_todo.len()) as u64, SeqCst);
        counters.done.store(0, SeqCst);
        let rules = node.rules.clone();
        let total = (todo.len() + drive_todo.len()) as u64;
        let on_done: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            if rules.retag.done.fetch_add(1, SeqCst) + 1 == total {
                done();
            }
        });
        let me = self.clone();
        std::thread::spawn(move || {
            if !drive_todo.is_empty() {
                // `on_done` is called once per file, as the local jobs' hooks are.
                if let Some(s) = me.syncer() {
                    s.reexamine(drive_todo, Some(on_done.clone()));
                }
            }
            for (s, rel) in todo {
                me.submit_with(&s, &rel, true, Priority::High, true, Some(on_done.clone()));
            }
        });
        true
    }

    /// Starts the watcher and its debouncer. Events are hints: each names a path to
    /// re-examine against the ledger, after it has been quiet for [`DEBOUNCE`].
    pub fn start_watcher(self: &Arc<Self>) -> Result<(), String> {
        let (tx, rx) = std::sync::mpsc::channel::<Hint>();
        let hint_tx = tx.clone();
        let watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
            let Ok(event) = res else { return };
            if matches!(
                event.kind,
                notify::EventKind::Access(notify::event::AccessKind::Open(_) | notify::event::AccessKind::Read)
            ) {
                return;
            }
            // A rename names the old path, then the new; the new one goes first so the move is
            // found while the old row still exists.
            for p in event.paths.into_iter().rev() {
                let _ = hint_tx.send(Hint::Path(p));
            }
        })
        .map_err(|e| e.to_string())?;
        *self.watcher.lock().unwrap_or_else(|e| e.into_inner()) = Some(watcher);
        *self.events.lock().unwrap_or_else(|e| e.into_inner()) = Some(tx);
        self.rewatch();
        let me = self.clone();
        std::thread::spawn(move || me.debounce(rx));
        Ok(())
    }

    /// Watches every registered source (call after the sources change).
    pub fn rewatch(&self) {
        use notify::{RecursiveMode, Watcher};
        let mut guard = self.watcher.lock().unwrap_or_else(|e| e.into_inner());
        let Some(w) = guard.as_mut() else { return };
        for s in self.node.registry.list() {
            let (path, mode) = match s.kind {
                Kind::Directory => (s.path_buf(), RecursiveMode::Recursive),
                Kind::File => (s.root(), RecursiveMode::NonRecursive),
            };
            // Watching a path twice is harmless; failures leave the scans to catch changes.
            let _ = w.watch(&path, mode);
        }
    }

    /// Stops watching a source.
    pub fn unwatch(&self, source: &Source) {
        use notify::Watcher;
        let mut guard = self.watcher.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(w) = guard.as_mut() {
            let path = if source.kind == Kind::Directory { source.path_buf() } else { source.root() };
            let _ = w.unwatch(&path);
        }
    }

    /// Stops the watcher (shutdown).
    pub fn stop_watcher(&self) {
        self.watcher.lock().unwrap_or_else(|e| e.into_inner()).take();
        self.events.lock().unwrap_or_else(|e| e.into_inner()).take();
    }

    fn debounce(self: Arc<Self>, rx: std::sync::mpsc::Receiver<Hint>) {
        // path -> (last event, order of first event in this window)
        let mut pending: HashMap<PathBuf, (Instant, u64)> = HashMap::new();
        let mut seq = 0u64;
        loop {
            match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(Hint::Path(p)) => {
                    seq += 1;
                    let e = pending.entry(p).or_insert((Instant::now(), seq));
                    e.0 = Instant::now();
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return,
            }
            let now = Instant::now();
            let mut ready: Vec<(u64, PathBuf)> = pending
                .iter()
                .filter(|(_, (t, _))| now.duration_since(*t) >= DEBOUNCE)
                .map(|(p, (_, s))| (*s, p.clone()))
                .collect();
            if ready.is_empty() {
                continue;
            }
            ready.sort();
            // Paths that exist first, missing ones after those finished: a rename's new path
            // must find the old row before the old path's removal deletes it.
            let (present, absent): (Vec<_>, Vec<_>) = ready.into_iter().map(|(_, p)| p).partition(|p| p.exists());
            let waiter = Waiter::default();
            for p in &present {
                pending.remove(p);
                self.hint(p, Some(&waiter));
            }
            if !absent.is_empty() {
                waiter.wait(Duration::from_secs(60));
            }
            for p in &absent {
                pending.remove(p);
                self.hint(p, None);
            }
        }
    }

    /// Acts on one hint: a file is re-examined; a directory (created, moved in or out, or
    /// deleted with its contents) makes its source be reconciled.
    fn hint(self: &Arc<Self>, path: &Path, waiter: Option<&Waiter>) {
        let Some((source, rel)) = self.node.registry.locate(path) else { return };
        if self.node.held.lock().unwrap_or_else(|e| e.into_inner()).contains(&source.id) {
            return;
        }
        if self.node.ignore.is_ignored(&rel, path.is_dir()) {
            // An ignored file that was indexed before the pattern was added is removed.
            if !path.is_dir() {
                self.submit(&source, &rel, false, Priority::High, false);
            }
            return;
        }
        let known = self
            .sid(&source)
            .ok()
            .and_then(|sid| self.node.index.reader().ok()?.file_by_path(sid, &rel).ok()?)
            .is_some();
        if path.is_dir() || (!path.exists() && !known) {
            self.reconcile_source(source);
        } else {
            self.submit_with(&source, &rel, false, Priority::High, false, waiter.map(Waiter::hook));
        }
    }
}

/// Polls until the ingestor is gone; settles the stores when its queue goes idle.
fn settle_loop(weak: std::sync::Weak<Ingestor>) {
    loop {
        std::thread::sleep(Duration::from_millis(250));
        let Some(ing) = weak.upgrade() else { return };
        ing.settle_if_idle();
        if ing.idle() {
            ing.demote_idle_if_due();
        }
    }
}

/// Calls its hook when dropped.
struct OnDrop(Option<Arc<dyn Fn() + Send + Sync>>);

impl Drop for OnDrop {
    fn drop(&mut self) {
        if let Some(f) = self.0.take() {
            f();
        }
    }
}

/// Counts jobs submitted with its hook and waits until they have all finished.
#[derive(Default, Clone)]
struct Waiter {
    outstanding: Arc<std::sync::atomic::AtomicI64>,
}

impl Waiter {
    fn hook(&self) -> Arc<dyn Fn() + Send + Sync> {
        self.outstanding.fetch_add(1, SeqCst);
        let o = self.outstanding.clone();
        Arc::new(move || {
            o.fetch_sub(1, SeqCst);
        })
    }

    fn wait(&self, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        while self.outstanding.load(SeqCst) > 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

/// The files under `root`, sorted by relative path in byte order, minus `.swarmignore`d
/// paths (whole directories are not descended into) and symlinks.
pub fn list_tree(root: &Path, ignore: &crate::swarmignore::SwarmIgnore) -> Vec<Listed> {
    let mut out = Vec::new();
    let mut stack = vec![PathBuf::new()];
    while let Some(dir_rel) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(root.join(&dir_rel)) else { continue };
        for entry in rd.flatten() {
            let Ok(ft) = entry.file_type() else { continue };
            let rel_path = dir_rel.join(entry.file_name());
            let rel = rel_path.to_string_lossy().replace('\\', "/");
            if ft.is_symlink() {
                continue;
            }
            if ft.is_dir() {
                if !ignore.is_ignored(&rel, true) {
                    stack.push(rel_path);
                }
            } else if ft.is_file() && !ignore.is_ignored(&rel, false) {
                if let Ok(stat) = index::stat_path(&entry.path()) {
                    out.push(Listed { rel_path: rel, stat });
                }
            }
        }
    }
    out.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
    out.dedup_by(|a, b| a.rel_path == b.rel_path);
    out
}

pub(crate) fn tabular_level_differs(node: &Node, f: &index::FileRecord, levels: &crate::levels::FileLevels) -> bool {
    let Some(t) = &node.tabular else { return false };
    if !pipeline::is_tabular(&f.rel_path) {
        return false;
    }
    let want = to_index(levels.strictest());
    t.files()
        .map(|all| all.iter().any(|r| r.source_id == f.source_id && r.rel_path == f.rel_path && r.level != want))
        .unwrap_or(false)
}

/// Now as RFC 3339 UTC (seconds).
pub fn now_rfc3339() -> String {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    rfc3339(secs as i64)
}

/// Unix seconds as RFC 3339 UTC.
pub fn rfc3339(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    // Civil from days (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}+00:00", rem / 3600, rem % 3600 / 60, rem % 60)
}

/// `Key` for a path's job (to cancel it).
pub fn key_for(sid: SourceId, rel: &str) -> Key {
    Key::new(job_key(sid, rel))
}

#[cfg(test)]
mod tests {
    #[test]
    fn rfc3339_known_dates() {
        assert_eq!(super::rfc3339(0), "1970-01-01T00:00:00+00:00");
        assert_eq!(super::rfc3339(1_794_787_632), "2026-11-16T00:07:12+00:00");
    }
}
