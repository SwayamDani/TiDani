//! The sync itself: a planner thread that lists the owner's files, decides what is new, changed,
//! renamed or gone, and runs each export-and-index as a governor job (at most
//! [`Config::max_in_flight`] at a time). See the crate documentation for the cloud's side.
//!
//! Failure handling, in short: rate limits and outages back the whole pass off (full jitter,
//! `Retry-After` honoured); a file Google refuses (`export_failed`) backs only that file off, and
//! an indexed file loses its index only after [`Config::access_lost_after`] consecutive failures
//! while other files still export; a refused refresh token, an unlinked account or a refused node
//! stop the pass and keep everything indexed.
//!
//! Nothing here logs a token, a header, a URL, a file name or file content: the [`Log`] gets
//! Drive file ids, counts and error kinds.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::Duration;

use governor::{Interrupt, JobContext, Outcome, Work};
use relay::clock::Clock;
use serde::Serialize;

use crate::api::{ApiError, CloudApi, SyncedFile};
use crate::backoff::{Backoff, Rng, SystemRng};
use crate::formats::{self, Plan};
use crate::state::{self, Entry, EntryStatus, LinkState, Persisted, StateCipher};
use crate::{DriveStats, Indexer, IngestResult, Jobs, LedgerOutcome, Log};

const REAUTH_REASON: &str = "drive: reauth_required";
const ACCESS_LOST_REASON: &str = "drive: access_lost";
/// How many times a refused submission is retried before the rest waits for the next pass.
const SUBMIT_ATTEMPTS: u32 = 5;
const SUBMIT_RETRY: Duration = Duration::from_millis(50);
/// How long [`Syncer::stop`] waits for jobs it already handed to the governor.
const STOP_GRACE: Duration = Duration::from_secs(5);

/// Called once when a re-examination's job ends or is dropped.
pub type OnDone = Arc<dyn Fn() + Send + Sync>;

/// Settings of the sync.
#[derive(Clone)]
pub struct Config {
    /// How often the owner's list is fetched (600 s).
    pub poll: Duration,
    /// How old a verified file may get before it is exported again to compare content (6 h).
    pub recheck_after: Duration,
    /// Jobs queued or running at once (2).
    pub max_in_flight: usize,
    /// Consecutive export failures (with the link otherwise working) before an indexed file is
    /// removed as inaccessible (3).
    pub access_lost_after: u32,
    /// Back-off base (30 s).
    pub backoff_base: Duration,
    /// Back-off ceiling (1 h).
    pub backoff_max: Duration,
    /// Where the sealed state is kept (`<home>/gdrive.state`).
    pub state_path: PathBuf,
    /// Jitter source.
    pub rng: Arc<dyn Rng>,
}

impl Config {
    /// The defaults, with the state at `state_path`.
    pub fn new(state_path: impl Into<PathBuf>) -> Config {
        Config {
            poll: Duration::from_secs(600),
            recheck_after: Duration::from_secs(6 * 3600),
            max_in_flight: 2,
            access_lost_after: 3,
            backoff_base: Duration::from_secs(30),
            backoff_max: Duration::from_secs(3600),
            state_path: state_path.into(),
            rng: Arc::new(SystemRng),
        }
    }

    fn backoff(&self) -> Backoff {
        Backoff { base: self.backoff_base, max: self.backoff_max }
    }
}

/// What a manual sync request asks for.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Trigger {
    /// Export every indexed file again to compare content, whatever its age.
    pub recheck_all: bool,
    /// Also index unchanged content again.
    pub force: bool,
}

/// What `GET /gdrive/status` shows.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Status {
    /// `idle`, `syncing`, `backing_off`, `reauth_required`, `not_linked`, `refused` or `stopped`.
    pub state: String,
    /// Files in the owner's list.
    pub files: usize,
    /// How many are indexed.
    pub indexed: usize,
    /// How many were skipped (unsupported or too large).
    pub skipped: usize,
    /// How many failed.
    pub failed: usize,
    /// How many are waiting.
    pub pending: usize,
    /// When the last pass ended (Unix seconds).
    pub last_pass_unix: Option<i64>,
    /// When the next is due (Unix seconds).
    pub next_pass_unix: Option<i64>,
    /// The kind of the last error (a word, never text from the network).
    pub last_error: Option<String>,
}

/// A ledger write the planner does after releasing the lock.
enum Op {
    Remove(String),
    Record(String, LedgerOutcome),
}

/// One export-and-index.
#[derive(Debug, Clone)]
struct FileJob {
    id: String,
    rel: String,
    /// The path to remove once `rel` is indexed (a rename).
    old_rel: Option<String>,
    force: bool,
    name: Option<String>,
    mime: Option<String>,
    modified_time: Option<String>,
}

struct Core {
    state: Persisted,
    in_flight: usize,
    pass_running: bool,
    wake: bool,
    trigger: Trigger,
    reexam: Vec<(String, Option<OnDone>)>,
    pass_blocked: bool,
    list_failures: u32,
    export_failures: u32,
    next_allowed: f64,
    last_export_ok: f64,
    deferred: bool,
    last_pass: Option<f64>,
    next_pass: f64,
    last_error: Option<&'static str>,
}

struct Shared {
    cfg: Config,
    cloud: Arc<dyn CloudApi>,
    indexer: Arc<dyn Indexer>,
    jobs: Arc<dyn Jobs>,
    stats: Arc<DriveStats>,
    cipher: Box<dyn StateCipher>,
    clock: Arc<dyn Clock>,
    log: Log,
    stop: AtomicBool,
    m: Mutex<Core>,
    cv: Condvar,
}

/// The Drive sync. Dropping it stops it.
pub struct Syncer {
    sh: Arc<Shared>,
    planner: Mutex<Option<JoinHandle<()>>>,
}

impl Syncer {
    /// Checks the saved state against the ledger, wipes the staging directory, and starts the
    /// planner: a first pass at once, then one every `cfg.poll` and on [`trigger`](Self::trigger).
    #[allow(clippy::too_many_arguments)]
    pub fn start(
        cfg: Config,
        cloud: Arc<dyn CloudApi>,
        indexer: Arc<dyn Indexer>,
        jobs: Arc<dyn Jobs>,
        stats: Arc<DriveStats>,
        cipher: Box<dyn StateCipher>,
        clock: Arc<dyn Clock>,
        log: Log,
    ) -> Arc<Syncer> {
        wipe_children(indexer.root());
        let mut persisted = match state::load(&cfg.state_path, &*cipher) {
            Ok(Some(p)) => p,
            Ok(None) => Persisted::default(),
            Err(e) => {
                log(&format!("gdrive: saved state unreadable, starting empty ({e})"));
                Persisted::default()
            }
        };
        reconcile(&mut persisted, &*indexer, &stats, &log);
        if state::save(&cfg.state_path, &*cipher, &persisted).is_err() {
            log("gdrive: state write failed");
        }
        let now = clock.unix();
        log(&format!("gdrive: started with {} known files", persisted.entries.len()));
        let core = Core {
            state: persisted,
            in_flight: 0,
            pass_running: false,
            wake: true,
            trigger: Trigger::default(),
            reexam: Vec::new(),
            pass_blocked: false,
            list_failures: 0,
            export_failures: 0,
            next_allowed: 0.0,
            last_export_ok: 0.0,
            deferred: false,
            last_pass: None,
            next_pass: now,
            last_error: None,
        };
        let sh = Arc::new(Shared {
            cfg,
            cloud,
            indexer,
            jobs,
            stats,
            cipher,
            clock,
            log,
            stop: AtomicBool::new(false),
            m: Mutex::new(core),
            cv: Condvar::new(),
        });
        let worker = sh.clone();
        let handle = std::thread::Builder::new().name("gdrive-sync".into()).spawn(move || worker.planner()).ok();
        Arc::new(Syncer { sh, planner: Mutex::new(handle) })
    }

    /// Asks for a pass now (merged with one already asked for).
    pub fn trigger(&self, t: Trigger) {
        let mut c = self.sh.lock();
        c.trigger.recheck_all |= t.recheck_all;
        c.trigger.force |= t.force;
        c.wake = true;
        self.sh.cv.notify_all();
    }

    /// Exports and indexes these relative paths again with `force` (the classification rules
    /// changed). `on_done` is called once per path when its job ends or is dropped; paths the sync
    /// does not know count as done at once.
    pub fn reexamine(&self, rels: Vec<String>, on_done: Option<OnDone>) {
        let mut c = self.sh.lock();
        for rel in rels {
            c.reexam.push((rel, on_done.clone()));
        }
        self.sh.cv.notify_all();
    }

    /// The status.
    pub fn status(&self) -> Status {
        let c = self.sh.lock();
        let now = self.sh.now();
        let count = |s: EntryStatus| c.state.entries.values().filter(|e| e.status == s).count();
        let state = if self.sh.stop.load(Ordering::SeqCst) {
            "stopped"
        } else {
            match c.state.link_state {
                LinkState::ReauthRequired => "reauth_required",
                LinkState::NotLinked => "not_linked",
                LinkState::Refused => "refused",
                LinkState::Ok if c.next_allowed > now => "backing_off",
                LinkState::Ok if c.pass_running || c.in_flight > 0 => "syncing",
                LinkState::Ok => "idle",
            }
        };
        Status {
            state: state.to_string(),
            files: c.state.entries.len(),
            indexed: count(EntryStatus::Indexed),
            skipped: count(EntryStatus::Skipped),
            failed: count(EntryStatus::Failed),
            pending: count(EntryStatus::Pending),
            last_pass_unix: c.last_pass.map(|t| t as i64),
            next_pass_unix: (!self.sh.stop.load(Ordering::SeqCst)).then_some(c.next_pass as i64),
            last_error: c.last_error.map(str::to_string),
        }
    }

    /// Waits until no pass is running and nothing is queued, running or deferred by a back-off,
    /// or `timeout` passes. `true` if idle.
    pub fn wait_idle(&self, timeout: Duration) -> bool {
        let deadline = std::time::Instant::now() + timeout;
        let mut c = self.sh.lock();
        loop {
            let stopped = self.sh.stop.load(Ordering::SeqCst);
            let quiet = !c.pass_running && c.in_flight == 0;
            if quiet && (stopped || (!c.wake && c.reexam.is_empty() && !c.deferred)) {
                return true;
            }
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                return false;
            }
            c = self.sh.wait(c, left.min(Duration::from_millis(50)));
        }
    }

    /// Stops the planner and waits for it, and briefly for jobs already handed to the governor
    /// (they end at their next check). Safe to call twice.
    pub fn stop(&self) {
        {
            let _c = self.sh.lock();
            self.sh.stop.store(true, Ordering::SeqCst);
            self.sh.cv.notify_all();
        }
        let handle = self.planner.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(h) = handle {
            let _ = h.join();
        }
        let deadline = std::time::Instant::now() + STOP_GRACE;
        let mut c = self.sh.lock();
        while c.in_flight > 0 && std::time::Instant::now() < deadline {
            c = self.sh.wait(c, Duration::from_millis(20));
        }
    }
}

impl Drop for Syncer {
    fn drop(&mut self) {
        self.stop();
    }
}

/// How a finished job's slot is released, and its callback fired exactly once.
struct Ticket {
    sh: Arc<Shared>,
    cb: Option<OnDone>,
    /// 0 while being submitted, 1 once accepted, 2 if dropped before acceptance was recorded.
    phase: Arc<AtomicU8>,
}

const SUBMITTING: u8 = 0;
const LIVE: u8 = 1;
const ENDED_EARLY: u8 = 2;

impl Drop for Ticket {
    fn drop(&mut self) {
        {
            let mut c = self.sh.lock();
            c.in_flight = c.in_flight.saturating_sub(1);
            self.sh.cv.notify_all();
        }
        // Dropped inside a refused `submit`: the caller retries or fires the callback itself.
        if self.phase.compare_exchange(SUBMITTING, ENDED_EARLY, Ordering::SeqCst, Ordering::SeqCst).is_err() {
            if let Some(cb) = &self.cb {
                cb();
            }
        }
    }
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Core> {
        self.m.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn wait<'a>(&self, guard: MutexGuard<'a, Core>, d: Duration) -> MutexGuard<'a, Core> {
        self.cv.wait_timeout(guard, d).unwrap_or_else(|e| e.into_inner()).0
    }

    fn now(&self) -> f64 {
        self.clock.unix()
    }

    fn log(&self, line: &str) {
        (self.log)(line);
    }

    fn stopped(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }

    fn persist(&self, c: &Core) {
        if state::save(&self.cfg.state_path, &*self.cipher, &c.state).is_err() {
            self.log("gdrive: state write failed");
        }
    }

    // ---- the planner ----------------------------------------------------------------------

    fn planner(self: Arc<Self>) {
        loop {
            let (trigger, reexam, pass) = {
                let mut c = self.lock();
                loop {
                    if self.stopped() {
                        return;
                    }
                    let now = self.now();
                    if c.wake || !c.reexam.is_empty() || now >= c.next_pass {
                        break;
                    }
                    let wait = (c.next_pass - now).clamp(0.001, 1.0);
                    c = self.wait(c, Duration::from_secs_f64(wait));
                }
                let pass = c.wake || self.now() >= c.next_pass;
                c.wake = false;
                c.pass_running = true;
                (std::mem::take(&mut c.trigger), std::mem::take(&mut c.reexam), pass)
            };
            if !reexam.is_empty() {
                self.run_reexam(reexam);
            }
            if pass && !self.stopped() {
                self.run_pass(trigger);
            }
            self.finish_pass(pass);
        }
    }

    fn finish_pass(&self, ran_pass: bool) {
        let mut c = self.lock();
        let now = self.now();
        c.pass_running = false;
        if ran_pass || c.next_pass <= now {
            c.last_pass = Some(now);
            let mut next = now + self.cfg.poll.as_secs_f64();
            if c.deferred {
                next = next.min(c.next_allowed.max(now + 0.02));
            }
            let retry = c
                .state
                .entries
                .values()
                .filter(|e| e.failures > 0 && e.next_attempt_unix > now)
                .map(|e| e.next_attempt_unix)
                .fold(f64::INFINITY, f64::min);
            c.next_pass = next.min(retry).max(now + 0.02).min(now + self.cfg.poll.as_secs_f64().max(0.02));
        }
        self.cv.notify_all();
    }

    fn run_pass(self: &Arc<Self>, t: Trigger) {
        {
            let mut c = self.lock();
            c.deferred = false;
            c.pass_blocked = false;
            if c.next_allowed > self.now() {
                c.deferred = true;
                drop(c);
                self.log("gdrive: pass postponed by back-off");
                return;
            }
        }
        match self.cloud.synced() {
            Ok(files) => {
                {
                    let mut c = self.lock();
                    c.list_failures = 0;
                    if matches!(c.state.link_state, LinkState::NotLinked | LinkState::Refused) {
                        c.state.link_state = LinkState::Ok;
                    }
                }
                self.plan_and_run(files, t);
            }
            Err(e) => {
                let mut c = self.lock();
                self.pass_error(&mut c, &e, false);
                self.persist(&c);
                drop(c);
                self.log(&format!("gdrive: listing failed ({})", e.kind()));
            }
        }
    }

    /// Records an error that concerns the whole pass: a back-off, or a stop with a link state.
    fn pass_error(&self, c: &mut Core, e: &ApiError, from_export: bool) {
        let now = self.now();
        c.last_error = Some(e.kind());
        match e {
            ApiError::ReauthRequired => {
                c.state.link_state = LinkState::ReauthRequired;
                c.pass_blocked = true;
            }
            ApiError::NotLinked => {
                c.state.link_state = LinkState::NotLinked;
                c.pass_blocked = true;
            }
            ApiError::Refused => {
                c.state.link_state = LinkState::Refused;
                c.pass_blocked = true;
            }
            _ => {
                let retry_after = match e {
                    ApiError::RateLimited { retry_after } => *retry_after,
                    _ => None,
                };
                // Several jobs failing together count as one failure.
                if c.next_allowed <= now {
                    let n = if from_export { &mut c.export_failures } else { &mut c.list_failures };
                    *n += 1;
                    let n = *n;
                    let delay = self.cfg.backoff().delay(n, retry_after, &*self.cfg.rng);
                    c.next_allowed = now + delay.as_secs_f64();
                }
                c.deferred = true;
            }
        }
    }

    fn plan_and_run(self: &Arc<Self>, files: Vec<SyncedFile>, t: Trigger) {
        let now = self.now();
        let mut ignored = 0usize;
        let mut wanted: BTreeMap<String, (SyncedFile, Plan)> = BTreeMap::new();
        for f in files {
            let Some(plan) = formats::plan(&f) else {
                ignored += 1;
                continue;
            };
            if f.trashed {
                continue;
            }
            wanted.entry(f.id.clone()).or_insert((f, plan));
        }
        if ignored > 0 {
            self.log(&format!("gdrive: ignored {ignored} listed files with unusable ids"));
        }

        // Files no longer listed (or trashed): everything indexed for them goes.
        let gone: Vec<(String, String)> = {
            let c = self.lock();
            c.state
                .entries
                .iter()
                .filter(|(id, _)| !wanted.contains_key(*id))
                .map(|(id, e)| (id.clone(), e.rel.clone()))
                .collect()
        };
        for (id, rel) in &gone {
            if self.stopped() {
                return;
            }
            self.indexer.remove(rel);
            self.stats.remove(rel);
            self.remove_staging(id);
        }
        if !gone.is_empty() {
            let mut c = self.lock();
            for (id, _) in &gone {
                c.state.entries.remove(id);
            }
            self.persist(&c);
            drop(c);
            self.log(&format!("gdrive: removed {} files no longer listed", gone.len()));
        }

        // What to do with each listed file.
        let mut jobs: Vec<FileJob> = Vec::new();
        let mut ops: Vec<Op> = Vec::new();
        {
            let mut c = self.lock();
            for (id, (f, plan)) in &wanted {
                let existing = c.state.entries.get(id).cloned();
                match plan {
                    Plan::Skip { rel, reason } => {
                        if let Some(e) = &existing {
                            if e.status == EntryStatus::Skipped && e.rel == *rel && e.reason == *reason {
                                continue;
                            }
                            ops.push(Op::Remove(e.rel.clone()));
                        }
                        ops.push(Op::Record(rel.clone(), LedgerOutcome::Skipped((*reason).to_string())));
                        c.state.entries.insert(
                            id.clone(),
                            Entry {
                                name: f.name.clone(),
                                mime: f.mime_type.clone(),
                                rel: rel.clone(),
                                status: EntryStatus::Skipped,
                                reason: (*reason).to_string(),
                                last_checked_unix: now,
                                modified_time: f.modified_time.clone(),
                                ..Entry::default()
                            },
                        );
                    }
                    Plan::Export { rel } => {
                        let job = |old_rel: Option<String>| FileJob {
                            id: id.clone(),
                            rel: rel.clone(),
                            old_rel,
                            force: t.force,
                            name: f.name.clone(),
                            mime: f.mime_type.clone(),
                            modified_time: f.modified_time.clone(),
                        };
                        match existing {
                            None => {
                                c.state.entries.insert(
                                    id.clone(),
                                    Entry {
                                        name: f.name.clone(),
                                        mime: f.mime_type.clone(),
                                        rel: rel.clone(),
                                        modified_time: f.modified_time.clone(),
                                        ..Entry::default()
                                    },
                                );
                                jobs.push(job(None));
                            }
                            Some(e) => {
                                if e.status == EntryStatus::Pending && e.rel != *rel {
                                    if let Some(m) = c.state.entries.get_mut(id) {
                                        m.rel = rel.clone();
                                    }
                                }
                                if self.is_due(&e, f, rel, t, now) {
                                    let old =
                                        (e.rel != *rel && e.status != EntryStatus::Pending).then(|| e.rel.clone());
                                    jobs.push(job(old));
                                }
                            }
                        }
                    }
                }
            }
            self.persist(&c);
        }
        for op in ops {
            match op {
                Op::Remove(rel) => {
                    self.indexer.remove(&rel);
                    self.stats.remove(&rel);
                }
                Op::Record(rel, outcome) => {
                    self.stats.remove(&rel);
                    self.indexer.record(&rel, outcome);
                }
            }
        }
        self.log(&format!("gdrive: listed {} files, {} to export", wanted.len(), jobs.len()));

        for job in jobs {
            if !self.dispatch(job, None) {
                break;
            }
        }
        self.drain();
        self.mark_reauth();
    }

    fn is_due(&self, e: &Entry, f: &SyncedFile, rel: &str, t: Trigger, now: f64) -> bool {
        if e.rel != rel || e.mime != f.mime_type || t.force {
            return true;
        }
        // A manual recheck overrides a file's own back-off (never the pass-wide one).
        let manual = t.recheck_all;
        if e.failures > 0 && now < e.next_attempt_unix && !manual {
            return false;
        }
        let modified = f.modified_time.is_some() && f.modified_time != e.modified_time;
        match e.status {
            EntryStatus::Pending => true,
            EntryStatus::Indexed => {
                modified || manual || e.last_checked_unix + self.cfg.recheck_after.as_secs_f64() <= now
            }
            EntryStatus::Failed => manual || modified || now >= e.next_attempt_unix,
            EntryStatus::Skipped => modified || manual,
        }
    }

    /// Waits for every job handed out to end.
    fn drain(&self) {
        let mut c = self.lock();
        while c.in_flight > 0 && !self.stopped() {
            c = self.wait(c, Duration::from_millis(100));
        }
    }

    /// Hands `job` to the governor when a slot is free. `false`: stop dispatching (stopping, the
    /// pass is blocked or backing off, or the governor keeps refusing); the callback has fired.
    fn dispatch(self: &Arc<Self>, job: FileJob, cb: Option<OnDone>) -> bool {
        let fire = |cb: &Option<OnDone>| {
            if let Some(cb) = cb {
                cb();
            }
        };
        let mut refusals = 0;
        loop {
            {
                let mut c = self.lock();
                loop {
                    if self.stopped() || c.pass_blocked {
                        drop(c);
                        fire(&cb);
                        return false;
                    }
                    if c.next_allowed > self.now() {
                        c.deferred = true;
                        drop(c);
                        fire(&cb);
                        return false;
                    }
                    if c.in_flight < self.cfg.max_in_flight.max(1) {
                        break;
                    }
                    c = self.wait(c, Duration::from_millis(100));
                }
                c.in_flight += 1;
            }
            let phase = Arc::new(AtomicU8::new(SUBMITTING));
            let ticket = Ticket { sh: self.clone(), cb: cb.clone(), phase: phase.clone() };
            let sh = self.clone();
            let j = job.clone();
            let work: Work = Box::new(move |ctx| {
                let _ticket = ticket;
                sh.run_job(ctx, j)
            });
            if self.jobs.submit(self.indexer.job_key(&job.rel), work) {
                if phase.compare_exchange(SUBMITTING, LIVE, Ordering::SeqCst, Ordering::SeqCst).is_err() {
                    fire(&cb);
                }
                return true;
            }
            refusals += 1;
            if refusals >= SUBMIT_ATTEMPTS {
                self.lock().deferred = true;
                fire(&cb);
                return false;
            }
            std::thread::sleep(SUBMIT_RETRY);
        }
    }

    fn run_reexam(self: &Arc<Self>, items: Vec<(String, Option<OnDone>)>) {
        self.lock().pass_blocked = false;
        for (rel, cb) in items {
            let job = {
                let c = self.lock();
                c.state.entries.iter().find(|(_, e)| e.rel == rel && e.status != EntryStatus::Pending).map(|(id, e)| {
                    FileJob {
                        id: id.clone(),
                        rel: rel.clone(),
                        old_rel: None,
                        force: true,
                        name: e.name.clone(),
                        mime: e.mime.clone(),
                        modified_time: e.modified_time.clone(),
                    }
                })
            };
            match job {
                Some(j) => {
                    self.dispatch(j, cb);
                }
                None => {
                    if let Some(cb) = cb {
                        cb();
                    }
                }
            }
        }
        self.drain();
    }

    /// After a pass that met `reauth_required`: files never indexed get a ledger row saying so.
    fn mark_reauth(&self) {
        let todo: Vec<(String, String)> = {
            let c = self.lock();
            if c.state.link_state != LinkState::ReauthRequired {
                return;
            }
            c.state
                .entries
                .iter()
                .filter(|(_, e)| {
                    matches!(e.status, EntryStatus::Pending | EntryStatus::Failed)
                        && e.hash.is_empty()
                        && e.reason != REAUTH_REASON
                        && e.reason != ACCESS_LOST_REASON
                })
                .map(|(id, e)| (id.clone(), e.rel.clone()))
                .collect()
        };
        for (id, rel) in &todo {
            self.indexer.record(rel, LedgerOutcome::Failed(REAUTH_REASON.to_string()));
            let mut c = self.lock();
            if let Some(e) = c.state.entries.get_mut(id) {
                e.status = EntryStatus::Failed;
                e.reason = REAUTH_REASON.to_string();
                e.next_attempt_unix = 0.0;
            }
        }
        if !todo.is_empty() {
            let c = self.lock();
            self.persist(&c);
        }
    }

    fn remove_staging(&self, id: &str) {
        if formats::valid_file_id(id) {
            let _ = std::fs::remove_dir_all(self.indexer.root().join(id));
        }
    }

    // ---- one file --------------------------------------------------------------------------

    fn run_job(&self, ctx: &mut JobContext, job: FileJob) -> Outcome {
        {
            let c = self.lock();
            if self.stopped() || c.pass_blocked || c.next_allowed > self.now() {
                return Outcome::Cancelled;
            }
        }
        if let Err(i) = ctx.check() {
            return i.into();
        }
        let (staged, file) = match Staged::create(self.indexer.root(), &job.rel) {
            Ok(s) => s,
            Err(_) => return self.file_failure(&job, &ApiError::Io),
        };
        let cap = self.indexer.max_bytes(&job.rel);
        let (result, why, flushed) = {
            let mut sink = Sink { out: BufWriter::new(file), ctx: &*ctx, stop: &self.stop, why: None };
            let result = self.cloud.export(&job.id, cap, &mut sink);
            let flushed = sink.out.flush().is_ok();
            (result, sink.why, flushed)
        };
        let download = match result {
            Ok(d) if flushed => d,
            Ok(_) => return self.file_failure(&job, &ApiError::Io),
            Err(e) => {
                if let Some(i) = why {
                    return i.into();
                }
                drop(staged);
                return self.download_error(&job, &e);
            }
        };
        let hash = download.hex();
        let now = self.now();
        let unchanged = {
            let mut c = self.lock();
            c.export_failures = 0;
            c.last_export_ok = now;
            c.state.link_state = LinkState::Ok;
            let same =
                c.state.entries.get(&job.id).is_some_and(|e| {
                    e.status == EntryStatus::Indexed && e.rel == job.rel && e.hash == hash && !job.force
                });
            if same {
                if let Some(e) = c.state.entries.get_mut(&job.id) {
                    base_update(e, &job);
                    e.last_checked_unix = now;
                }
                self.persist(&c);
            }
            same
        };
        if unchanged {
            return Outcome::Done;
        }
        let ingested = self.indexer.ingest(ctx, &job.rel, job.force);
        drop(staged);
        let remove_old = || {
            if let Some(old) = job.old_rel.as_deref().filter(|o| *o != job.rel) {
                self.indexer.remove(old);
                self.stats.remove(old);
            }
        };
        let recheck = self.cfg.recheck_after.as_secs_f64();
        match ingested {
            IngestResult::Indexed { stat } => {
                self.stats.set(&job.rel, stat);
                remove_old();
                self.settle(&job, |e| {
                    e.status = EntryStatus::Indexed;
                    e.reason.clear();
                    e.hash = hash;
                    e.stat = Some(stat);
                    e.last_checked_unix = now;
                    e.next_attempt_unix = 0.0;
                });
                Outcome::Done
            }
            IngestResult::Recorded { skipped, reason } => {
                self.stats.remove(&job.rel);
                remove_old();
                self.settle(&job, |e| {
                    e.status = if skipped { EntryStatus::Skipped } else { EntryStatus::Failed };
                    e.reason = reason;
                    e.hash.clear();
                    e.stat = None;
                    e.last_checked_unix = now;
                    e.next_attempt_unix = if skipped { 0.0 } else { now + recheck };
                });
                Outcome::Done
            }
            IngestResult::Failed(reason) => {
                self.stats.remove(&job.rel);
                self.indexer.record(&job.rel, LedgerOutcome::Failed(reason.clone()));
                remove_old();
                self.settle(&job, |e| {
                    e.status = EntryStatus::Failed;
                    e.reason = reason;
                    e.hash.clear();
                    e.stat = None;
                    e.last_checked_unix = now;
                    e.next_attempt_unix = now + recheck;
                });
                self.log(&format!("gdrive: {} could not be indexed", job.id));
                Outcome::Done
            }
            IngestResult::Cancelled => Outcome::Cancelled,
        }
    }

    /// Updates the job's entry (rel, listing data, failures cleared), then `f`, and saves.
    fn settle(&self, job: &FileJob, f: impl FnOnce(&mut Entry)) {
        let mut c = self.lock();
        if let Some(e) = c.state.entries.get_mut(&job.id) {
            base_update(e, job);
            e.rel = job.rel.clone();
            f(e);
        }
        self.persist(&c);
    }

    fn download_error(&self, job: &FileJob, e: &ApiError) -> Outcome {
        match e {
            ApiError::TooLarge => {
                let was_indexed =
                    self.lock().state.entries.get(&job.id).is_some_and(|x| x.status == EntryStatus::Indexed);
                if was_indexed {
                    self.indexer.remove(&job.rel);
                }
                if let Some(old) = job.old_rel.as_deref().filter(|o| *o != job.rel) {
                    self.indexer.remove(old);
                    self.stats.remove(old);
                }
                self.stats.remove(&job.rel);
                self.indexer.record(&job.rel, LedgerOutcome::Skipped("too_large".to_string()));
                let now = self.now();
                self.settle(job, |x| {
                    x.status = EntryStatus::Skipped;
                    x.reason = "too_large".to_string();
                    x.hash.clear();
                    x.stat = None;
                    x.last_checked_unix = now;
                });
                self.log(&format!("gdrive: {} skipped (too_large)", job.id));
                Outcome::Done
            }
            ApiError::ExportFailed | ApiError::Io | ApiError::BadResponse => self.file_failure(job, e),
            _ => {
                let mut c = self.lock();
                self.pass_error(&mut c, e, true);
                self.persist(&c);
                drop(c);
                self.log(&format!("gdrive: {} not exported ({})", job.id, e.kind()));
                Outcome::Cancelled
            }
        }
    }

    /// One file failed on its own: back that file off; remove an indexed file only when it keeps
    /// failing while other files export.
    fn file_failure(&self, job: &FileJob, e: &ApiError) -> Outcome {
        enum Action {
            Keep,
            Lost,
            Record(&'static str),
        }
        let reason = match e {
            ApiError::ExportFailed => "drive: export_failed (will retry)",
            ApiError::Io => "drive: write_failed (will retry)",
            _ => "drive: bad_response (will retry)",
        };
        let now = self.now();
        let action = {
            let mut c = self.lock();
            c.last_error = Some(e.kind());
            let last_ok = c.last_export_ok;
            let Some(entry) = c.state.entries.get_mut(&job.id) else { return Outcome::Cancelled };
            entry.failures += 1;
            let first = *entry.first_failure_unix.get_or_insert(now);
            let delay = self.cfg.backoff().delay(entry.failures, None, &*self.cfg.rng);
            entry.next_attempt_unix = now + delay.as_secs_f64();
            let lost = matches!(e, ApiError::ExportFailed)
                && entry.status == EntryStatus::Indexed
                && entry.failures >= self.cfg.access_lost_after
                && last_ok > first;
            let action = if lost {
                entry.status = EntryStatus::Failed;
                entry.reason = ACCESS_LOST_REASON.to_string();
                entry.hash.clear();
                entry.stat = None;
                Action::Lost
            } else if entry.status == EntryStatus::Indexed
                || entry.reason == reason
                || (entry.reason == ACCESS_LOST_REASON && matches!(e, ApiError::ExportFailed))
            {
                Action::Keep
            } else {
                entry.status = EntryStatus::Failed;
                entry.reason = reason.to_string();
                Action::Record(reason)
            };
            self.persist(&c);
            action
        };
        match action {
            Action::Keep => {}
            Action::Lost => {
                self.indexer.remove(&job.rel);
                self.stats.remove(&job.rel);
                self.indexer.record(&job.rel, LedgerOutcome::Failed(ACCESS_LOST_REASON.to_string()));
                self.log(&format!("gdrive: {} no longer accessible", job.id));
            }
            Action::Record(reason) => {
                self.indexer.record(&job.rel, LedgerOutcome::Failed(reason.to_string()));
                self.log(&format!("gdrive: {} not exported ({})", job.id, e.kind()));
            }
        }
        Outcome::Done
    }
}

/// What every settled job writes to its entry: the listing's data, failures cleared.
fn base_update(e: &mut Entry, job: &FileJob) {
    e.name = job.name.clone();
    e.mime = job.mime.clone();
    e.modified_time = job.modified_time.clone();
    e.failures = 0;
    e.first_failure_unix = None;
}

/// Startup consistency between the saved state and the ledger.
fn reconcile(persisted: &mut Persisted, indexer: &dyn Indexer, stats: &DriveStats, log: &Log) {
    let ledger: HashMap<String, crate::Stat> = indexer.ledger().into_iter().collect();
    stats.clear();
    let mut reexport = 0usize;
    let mut held: HashSet<String> = HashSet::new();
    for e in persisted.entries.values_mut() {
        if e.status == EntryStatus::Pending {
            continue;
        }
        match ledger.get(&e.rel) {
            Some(stat) => {
                held.insert(e.rel.clone());
                if e.status == EntryStatus::Indexed {
                    e.stat = Some(*stat);
                    stats.set(&e.rel, *stat);
                }
            }
            None => {
                // The index lost it: export it again.
                *e = Entry {
                    name: e.name.take(),
                    mime: e.mime.take(),
                    rel: std::mem::take(&mut e.rel),
                    ..Entry::default()
                };
                reexport += 1;
            }
        }
    }
    let orphans: Vec<&String> = ledger.keys().filter(|rel| !held.contains(*rel)).collect();
    for rel in &orphans {
        indexer.remove(rel);
    }
    if !orphans.is_empty() || reexport > 0 {
        log(&format!(
            "gdrive: consistency check removed {} orphaned rows, {} files to export again",
            orphans.len(),
            reexport
        ));
    }
}

/// Removes everything inside `root` (staging leftovers of a crash), keeping `root`.
fn wipe_children(root: &Path) {
    let Ok(entries) = std::fs::read_dir(root) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
        let _ = if is_dir { std::fs::remove_dir_all(&path) } else { std::fs::remove_file(&path) };
    }
}

/// A staged file that is deleted, with its directory, when dropped.
struct Staged {
    path: PathBuf,
    dir: PathBuf,
}

impl Staged {
    /// Creates `root/rel` owner-only (parents 0700, file 0600 from the first byte).
    fn create(root: &Path, rel: &str) -> std::io::Result<(Staged, std::fs::File)> {
        let path = root.join(rel);
        let dir = path.parent().map(Path::to_path_buf).ok_or_else(|| std::io::Error::other("no parent"))?;
        state::create_private_dir_all(&dir)?;
        let _ = std::fs::remove_file(&path);
        let file = state::private_file(&path)?;
        Ok((Staged { path, dir }, file))
    }
}

impl Drop for Staged {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
        let _ = std::fs::remove_dir(&self.dir);
    }
}

/// The download's sink: the staging file, ending the download when the job is cancelled, times
/// out or the sync stops.
struct Sink<'a> {
    out: BufWriter<std::fs::File>,
    ctx: &'a JobContext,
    stop: &'a AtomicBool,
    why: Option<Interrupt>,
}

impl Write for Sink<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if self.stop.load(Ordering::SeqCst) {
            self.why = Some(Interrupt::Cancelled);
            return Err(std::io::Error::other("interrupted"));
        }
        if let Err(i) = self.ctx.check() {
            self.why = Some(i);
            return Err(std::io::Error::other("interrupted"));
        }
        self.out.write(buf)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.out.flush()
    }
}
