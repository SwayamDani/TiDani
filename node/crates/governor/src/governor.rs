//! The governor: worker threads over the bounded queue, gated by the policy.
//!
//! Threads and channels, no async runtime. See the README for why.

use std::collections::HashMap;
use std::fmt;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::budget::Budget;
use crate::clock::{Clock, SystemClock};
use crate::job::{Class, Fail, JobContext, JobSpec, Key, Outcome, Report, Work};
use crate::policy::{Override, Policy, State, Status};
use crate::priority::{Applied, BackgroundGuard};
use crate::queue::{Pushed, Queue};
use crate::settings::{PolicySettings, Settings};
use crate::signals::{Sample, Signals, SystemSignals};

thread_local! {
    static IS_WORKER: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// How a worker re-checks a slow-down gap. Only used while a gap is pending.
const GAP_POLL: Duration = Duration::from_millis(20);

/// Why a submission was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum RejectReason {
    /// The queue is at capacity (back-pressure).
    #[error("the work queue is full")]
    Full,
    /// The governor is shutting down.
    #[error("the governor is shut down")]
    Closed,
    /// A job tried to wait for queue space from a worker thread, which could
    /// deadlock when every worker does it. Use `try_submit` and re-queue.
    #[error("a worker thread may not wait for queue space")]
    WouldDeadlock,
}

/// A refused submission, with the work handed back so the caller can retry.
pub struct Rejected {
    /// Why.
    pub reason: RejectReason,
    /// The work that was not queued.
    pub work: Work,
}

impl fmt::Debug for Rejected {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Rejected({:?})", self.reason)
    }
}

impl fmt::Display for Rejected {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.reason.fmt(f)
    }
}

impl std::error::Error for Rejected {}

/// What happened to an accepted submission.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Submitted {
    /// Added to the queue.
    Queued,
    /// Merged into a job of the same class and key that was already waiting.
    Coalesced,
}

/// What a cancel found.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Cancelled {
    /// Waiting jobs removed.
    pub queued: usize,
    /// Running jobs signalled to stop at their next checkpoint.
    pub running: usize,
}

/// Counters since start.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Stats {
    /// Jobs waiting now.
    pub queued: usize,
    /// Jobs running now.
    pub running: usize,
    /// Finished `Done`.
    pub done: u64,
    /// Finished `Skipped`.
    pub skipped: u64,
    /// Finished `Failed`.
    pub failed: u64,
    /// Finished `Cancelled`, or removed from the queue by a cancel.
    pub cancelled: u64,
    /// Submissions merged into a waiting job.
    pub coalesced: u64,
    /// Non-blocking submissions refused because the queue was full.
    pub rejected_full: u64,
}

/// What shutdown did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShutdownReport {
    /// Waiting jobs dropped unrun. They are derived work: the next
    /// reconciliation finds the files again.
    pub discarded: usize,
}

struct Running {
    class: Class,
    key: Key,
    cancel: Arc<AtomicBool>,
}

struct Inner {
    queue: Queue,
    running: HashMap<u64, Running>,
    next_run: u64,
    closing: bool,
    gap_until: Vec<Duration>,
    stats: Stats,
}

type Observer = Arc<dyn Fn(&Report) + Send + Sync>;

struct Shared {
    inner: Mutex<Inner>,
    /// Workers wait here for jobs, a state change or shutdown.
    work_cv: Condvar,
    /// Blocked submitters wait here for space.
    space_cv: Condvar,
    /// `wait_idle` waits here.
    idle_cv: Condvar,
    policy: Mutex<Policy>,
    last_sample: Mutex<Sample>,
    gate: AtomicU8,
    /// Idle and plugged in (see `Status::boosted`).
    boosted: AtomicBool,
    clock: Arc<dyn Clock>,
    signals: Arc<dyn Signals>,
    settings: Mutex<Settings>,
    observer: Option<Observer>,
    stop: (Mutex<bool>, Condvar),
    priorities: Mutex<Vec<Option<Applied>>>,
    budget: Budget,
    lower_priority: bool,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

fn gate_of(s: State) -> u8 {
    match s {
        State::Run => 0,
        State::Slow => 1,
        State::Pause => 2,
    }
}

impl Shared {
    /// Workers allowed to start jobs in the current state.
    fn allowed(&self) -> usize {
        match self.gate.load(Ordering::SeqCst) {
            0 if self.boosted.load(Ordering::SeqCst) => self.budget.boost_workers,
            0 => self.budget.workers,
            1 => 1,
            _ => 0,
        }
    }

    fn apply(&self, status: Status) {
        let before = self.gate.swap(gate_of(status.state), Ordering::SeqCst);
        let was_boosted = self.boosted.swap(status.boosted, Ordering::SeqCst);
        if before != gate_of(status.state) || was_boosted != status.boosted {
            // Take the lock so a worker between its check and its wait cannot miss this.
            let _g = lock(&self.inner);
            self.work_cv.notify_all();
        }
    }

    fn tick(&self) -> Status {
        let sample = self.signals.sample();
        *lock(&self.last_sample) = sample.clone();
        let status = lock(&self.policy).update(self.clock.now(), &sample);
        self.apply(status);
        status
    }

    /// Re-evaluate with the last sample (after an override or settings change).
    fn refresh(&self) -> Status {
        let sample = lock(&self.last_sample).clone();
        let status = lock(&self.policy).update(self.clock.now(), &sample);
        self.apply(status);
        status
    }
}

/// Builds a [`Governor`].
pub struct Builder {
    settings: Settings,
    budget: Option<Budget>,
    signals: Option<Arc<dyn Signals>>,
    clock: Option<Arc<dyn Clock>>,
    observer: Option<Observer>,
    manual: bool,
    lower_priority: bool,
}

impl Builder {
    /// Use these signals instead of the real machine's.
    pub fn signals(mut self, s: Arc<dyn Signals>) -> Builder {
        self.signals = Some(s);
        self
    }

    /// Use this clock instead of the system's.
    pub fn clock(mut self, c: Arc<dyn Clock>) -> Builder {
        self.clock = Some(c);
        self
    }

    /// Use this budget instead of one derived from the machine's cores.
    pub fn budget(mut self, b: Budget) -> Builder {
        self.budget = Some(b);
        self
    }

    /// Called, on the worker thread, with every finished job's report. This is
    /// where a ledger writer records `skipped` and `failed` outcomes.
    pub fn observer(mut self, f: impl Fn(&Report) + Send + Sync + 'static) -> Builder {
        self.observer = Some(Arc::new(f));
        self
    }

    /// Do not start the sampling thread: the host calls [`Governor::tick`].
    /// For tests.
    pub fn manual_ticks(mut self) -> Builder {
        self.manual = true;
        self
    }

    /// Whether workers lower their own CPU and I/O priority (default true).
    pub fn lower_priority(mut self, yes: bool) -> Builder {
        self.lower_priority = yes;
        self
    }

    /// Start the workers (and the sampling thread unless manual).
    pub fn start(self) -> Governor {
        let budget = self.budget.unwrap_or_else(|| Budget::detect(&self.settings.budget));
        let clock = self.clock.unwrap_or_else(|| Arc::new(SystemClock::new()));
        let signals = self.signals.unwrap_or_else(|| Arc::new(SystemSignals::new()));
        // Threads for the boosted level exist from the start; the gate lets only
        // `workers` of them take jobs until the machine is idle and plugged in.
        let max_workers = budget.workers.max(budget.boost_workers);
        let shared = Arc::new(Shared {
            inner: Mutex::new(Inner {
                queue: Queue::new(self.settings.queue_capacity),
                running: HashMap::new(),
                next_run: 0,
                closing: false,
                gap_until: vec![Duration::ZERO; max_workers],
                stats: Stats::default(),
            }),
            work_cv: Condvar::new(),
            space_cv: Condvar::new(),
            idle_cv: Condvar::new(),
            policy: Mutex::new(Policy::new(self.settings.policy.clone())),
            last_sample: Mutex::new(Sample::unknown()),
            gate: AtomicU8::new(0),
            boosted: AtomicBool::new(false),
            clock,
            signals,
            settings: Mutex::new(self.settings),
            observer: self.observer,
            stop: (Mutex::new(false), Condvar::new()),
            priorities: Mutex::new(vec![None; max_workers]),
            budget,
            lower_priority: self.lower_priority,
        });
        // Know the machine's state before the first job is picked.
        shared.tick();

        let mut threads = Vec::new();
        for idx in 0..max_workers {
            let s = Arc::clone(&shared);
            if let Ok(h) =
                std::thread::Builder::new().name(format!("governor-worker-{idx}")).spawn(move || worker_loop(&s, idx))
            {
                threads.push(h);
            }
        }
        if !self.manual {
            let s = Arc::clone(&shared);
            if let Ok(h) = std::thread::Builder::new().name("governor-monitor".into()).spawn(move || monitor_loop(&s)) {
                threads.push(h);
            }
        }
        Governor { shared, threads: Mutex::new(threads) }
    }
}

/// The resource governor. Dropping it shuts it down.
pub struct Governor {
    shared: Arc<Shared>,
    threads: Mutex<Vec<JoinHandle<()>>>,
}

impl Governor {
    /// Start building a governor from `settings`.
    pub fn builder(settings: Settings) -> Builder {
        Builder {
            settings,
            budget: None,
            signals: None,
            clock: None,
            observer: None,
            manual: false,
            lower_priority: true,
        }
    }

    /// The thread budget in force. Fill `embed::Options` from it.
    pub fn budget(&self) -> Budget {
        self.shared.budget
    }

    /// Whether the PC is idle and plugged in right now, so more than the
    /// normal number of workers may take jobs (`Budget::boost_workers`).
    pub fn boosted(&self) -> bool {
        self.shared.boosted.load(Ordering::SeqCst)
    }

    /// Workers that may start jobs at this moment: the boosted count while
    /// `boosted()`, one while slowed, none while paused.
    pub fn workers_allowed(&self) -> usize {
        self.shared.allowed()
    }

    /// Embedder threads for the current level: `Budget::boost_embed_threads`
    /// while `boosted()`, else `Budget::embed_threads`. An embedder's pool is
    /// fixed when it is created, so callers ask again before each job and
    /// rebuild when the number changed.
    pub fn embed_threads(&self) -> usize {
        let b = &self.shared.budget;
        if self.boosted() {
            b.boost_embed_threads
        } else {
            b.embed_threads
        }
    }

    /// Add a job without waiting. A full queue refuses it, handing the work
    /// back; a job whose class and key are already waiting is merged and
    /// needs no space.
    pub fn try_submit(&self, spec: JobSpec, work: Work) -> Result<Submitted, Rejected> {
        self.submit_inner(spec, work, Some(Duration::ZERO))
    }

    /// Add a job, waiting for space (back-pressure on the producer). `wait`
    /// is real time; `None` waits as long as it takes. Refused with
    /// `WouldDeadlock` when called from a worker thread.
    pub fn submit(&self, spec: JobSpec, work: Work, wait: Option<Duration>) -> Result<Submitted, Rejected> {
        if IS_WORKER.with(std::cell::Cell::get) {
            return Err(Rejected { reason: RejectReason::WouldDeadlock, work });
        }
        self.submit_inner(spec, work, wait)
    }

    fn submit_inner(&self, spec: JobSpec, mut work: Work, wait: Option<Duration>) -> Result<Submitted, Rejected> {
        let sh = &*self.shared;
        let give_up = wait.map(|w| Instant::now() + w);
        let mut g = lock(&sh.inner);
        loop {
            if g.closing {
                return Err(Rejected { reason: RejectReason::Closed, work });
            }
            let (class, key, supersede) = (spec.class, spec.key.clone(), spec.supersede_running);
            match g.queue.push(spec.clone(), work) {
                Ok(pushed) => {
                    if supersede {
                        for r in g.running.values().filter(|r| r.class == class && r.key == key) {
                            r.cancel.store(true, Ordering::SeqCst);
                        }
                    }
                    return Ok(match pushed {
                        Pushed::Queued => {
                            // All, not one: the threads beyond the allowed count (boost workers while
                            // not boosted, all but one when slow) wait on this too, and waking only
                            // one of those would strand the job until something else woke everyone.
                            sh.work_cv.notify_all();
                            Submitted::Queued
                        }
                        Pushed::Coalesced => {
                            g.stats.coalesced += 1;
                            Submitted::Coalesced
                        }
                    });
                }
                Err(back) => work = back,
            }
            let remaining = match give_up {
                None => None,
                Some(t) => {
                    let now = Instant::now();
                    if now >= t {
                        g.stats.rejected_full += 1;
                        return Err(Rejected { reason: RejectReason::Full, work });
                    }
                    Some(t - now)
                }
            };
            g = match remaining {
                None => sh.space_cv.wait(g).unwrap_or_else(|p| p.into_inner()),
                Some(r) => sh.space_cv.wait_timeout(g, r).unwrap_or_else(|p| p.into_inner()).0,
            };
        }
    }

    /// Cancel every job for `key`: waiting ones are removed, running ones are
    /// told to stop at their next checkpoint (they finish their current
    /// transaction; nothing is interrupted mid-write).
    pub fn cancel(&self, key: &Key) -> Cancelled {
        let sh = &*self.shared;
        let mut g = lock(&sh.inner);
        let queued = g.queue.cancel(key);
        let mut running = 0;
        for r in g.running.values().filter(|r| &r.key == key) {
            r.cancel.store(true, Ordering::SeqCst);
            running += 1;
        }
        g.stats.cancelled += queued as u64;
        sh.space_cv.notify_all();
        sh.idle_cv.notify_all();
        Cancelled { queued, running }
    }

    /// Cancel only the job of one class for `key`.
    pub fn cancel_job(&self, class: Class, key: &Key) -> Cancelled {
        let sh = &*self.shared;
        let mut g = lock(&sh.inner);
        let queued = usize::from(g.queue.cancel_one(class, key));
        let mut running = 0;
        for r in g.running.values().filter(|r| r.class == class && &r.key == key) {
            r.cancel.store(true, Ordering::SeqCst);
            running += 1;
        }
        g.stats.cancelled += queued as u64;
        sh.space_cv.notify_all();
        sh.idle_cv.notify_all();
        Cancelled { queued, running }
    }

    /// Take a sample and re-evaluate the policy now. The sampling thread does
    /// this every `sample_interval_secs`; tests with `manual_ticks` call it.
    pub fn tick(&self) -> Status {
        self.shared.tick()
    }

    /// The current state and reason, for the local API ("paused: on battery").
    pub fn status(&self) -> Status {
        lock(&self.shared.policy).status()
    }

    /// The most recent signal sample.
    pub fn last_sample(&self) -> Sample {
        lock(&self.shared.last_sample).clone()
    }

    /// Owner override: pause now.
    pub fn pause_now(&self) -> Status {
        lock(&self.shared.policy).set_override(Override::PauseNow);
        self.shared.refresh()
    }

    /// Owner override: run at the full budget regardless of signals, for
    /// `for_` (real or fake clock time) or until cleared.
    pub fn run_now(&self, for_: Option<Duration>) -> Status {
        let until = for_.map(|d| self.shared.clock.now() + d);
        lock(&self.shared.policy).set_override(Override::RunNow { until });
        self.shared.refresh()
    }

    /// Owner override: back to following the signals.
    pub fn clear_override(&self) -> Status {
        lock(&self.shared.policy).set_override(Override::None);
        self.shared.refresh()
    }

    /// Change the policy settings; effective immediately.
    pub fn set_policy(&self, p: PolicySettings) -> Status {
        lock(&self.shared.settings).policy = p.clone();
        lock(&self.shared.policy).set_settings(p);
        self.shared.refresh()
    }

    /// Counters and queue depth.
    pub fn stats(&self) -> Stats {
        let g = lock(&self.shared.inner);
        Stats { queued: g.queue.len(), running: g.running.len(), ..g.stats }
    }

    /// What each worker managed to lower, in worker order; `None` until the
    /// worker started or if it could not lower anything.
    pub fn worker_priorities(&self) -> Vec<Option<Applied>> {
        lock(&self.shared.priorities).clone()
    }

    /// Wait (real time) until nothing is queued or running. False on timeout,
    /// which is what happens while paused with work waiting.
    pub fn wait_idle(&self, timeout: Duration) -> bool {
        let sh = &*self.shared;
        let give_up = Instant::now() + timeout;
        let mut g = lock(&sh.inner);
        while g.queue.len() > 0 || !g.running.is_empty() {
            let now = Instant::now();
            if now >= give_up {
                return false;
            }
            g = sh.idle_cv.wait_timeout(g, give_up - now).unwrap_or_else(|p| p.into_inner()).0;
        }
        true
    }

    /// Stop accepting work (later submissions get `Closed`), drop what is waiting, let running jobs finish
    /// (each completes its transaction), and join every thread.
    pub fn shutdown(&self) -> ShutdownReport {
        self.stop()
    }

    fn stop(&self) -> ShutdownReport {
        let sh = &*self.shared;
        let discarded = {
            let mut g = lock(&sh.inner);
            g.closing = true;
            let n = g.queue.clear();
            g.stats.cancelled += n as u64;
            sh.work_cv.notify_all();
            sh.space_cv.notify_all();
            sh.idle_cv.notify_all();
            n
        };
        {
            *lock(&sh.stop.0) = true;
            sh.stop.1.notify_all();
        }
        let handles: Vec<JoinHandle<()>> = std::mem::take(&mut *lock(&self.threads));
        let me = std::thread::current().id();
        for h in handles {
            // A job that drops the last reference to the governor runs this on a
            // worker; it cannot join itself.
            if h.thread().id() != me {
                let _ = h.join();
            }
        }
        ShutdownReport { discarded }
    }
}

impl Drop for Governor {
    fn drop(&mut self) {
        self.stop();
    }
}

fn monitor_loop(sh: &Shared) {
    loop {
        sh.tick();
        let secs = lock(&sh.settings).sample_interval_secs.max(1);
        let (m, cv) = &sh.stop;
        let g = lock(m);
        if *g {
            return;
        }
        let (g, _) =
            cv.wait_timeout_while(g, Duration::from_secs(secs), |stopped| !*stopped).unwrap_or_else(|p| p.into_inner());
        if *g {
            return;
        }
    }
}

fn worker_loop(sh: &Shared, idx: usize) {
    IS_WORKER.with(|w| w.set(true));
    // Held for the life of the thread. On Linux this cannot be undone anyway,
    // and ONNX Runtime threads created from this thread inherit it.
    let _bg = if sh.lower_priority { BackgroundGuard::enter().ok() } else { None };
    if let Some(slot) = lock(&sh.priorities).get_mut(idx) {
        *slot = _bg.as_ref().map(BackgroundGuard::applied);
    }

    loop {
        let (run_id, spec, work, cancel) = {
            let mut g = lock(&sh.inner);
            loop {
                if g.closing {
                    return;
                }
                let gated_open = idx < sh.allowed();
                let in_gap = sh.gate.load(Ordering::SeqCst) == 1 && g.gap_until[idx] > sh.clock.now();
                if gated_open && !in_gap {
                    let Inner { queue, running, .. } = &mut *g;
                    if let Some(e) = queue.pick(|k| running.values().any(|r| &r.key == k)) {
                        let id = g.next_run;
                        g.next_run += 1;
                        let cancel = Arc::new(AtomicBool::new(false));
                        g.running.insert(
                            id,
                            Running { class: e.spec.class, key: e.spec.key.clone(), cancel: Arc::clone(&cancel) },
                        );
                        break (id, e.spec, e.work, cancel);
                    }
                }
                g = if gated_open && in_gap {
                    sh.work_cv.wait_timeout(g, GAP_POLL).unwrap_or_else(|p| p.into_inner()).0
                } else {
                    sh.work_cv.wait(g).unwrap_or_else(|p| p.into_inner())
                };
            }
        };
        // A queue slot is free.
        sh.space_cv.notify_one();

        let (timeout_secs, memory) = {
            let s = lock(&sh.settings);
            (s.limits.timeout_secs, s.limits.memory_bytes)
        };
        let started = sh.clock.now();
        let timeout = Duration::from_secs(timeout_secs);
        let mut ctx = JobContext {
            cancel,
            clock: Arc::clone(&sh.clock),
            deadline: (timeout_secs > 0).then(|| started + timeout),
            timeout,
            memory_limit: memory,
            reserved: 0,
        };
        let outcome = match catch_unwind(AssertUnwindSafe(|| work(&mut ctx))) {
            Ok(o) => o,
            Err(p) => {
                let msg = p
                    .downcast_ref::<&str>()
                    .map(|s| (*s).to_string())
                    .or_else(|| p.downcast_ref::<String>().cloned())
                    .unwrap_or_default();
                Outcome::Failed(Fail::Panicked(msg))
            }
        };
        let finished = sh.clock.now();
        let elapsed = finished.saturating_sub(started);
        let overran =
            ctx.deadline.is_some_and(|d| finished > d) && !matches!(outcome, Outcome::Failed(Fail::TimedOut { .. }));
        let report = Report { class: spec.class, key: spec.key, outcome, elapsed, overran };
        if let Some(obs) = &sh.observer {
            // Observer panics must not kill the worker.
            let _ = catch_unwind(AssertUnwindSafe(|| obs(&report)));
        }

        let (ratio, cap) = {
            let s = lock(&sh.settings);
            (s.policy.slow_gap_ratio, s.policy.slow_gap_max_secs)
        };
        let mut g = lock(&sh.inner);
        g.running.remove(&run_id);
        match report.outcome {
            Outcome::Done => g.stats.done += 1,
            Outcome::Cancelled => g.stats.cancelled += 1,
            Outcome::Skipped(_) => g.stats.skipped += 1,
            Outcome::Failed(_) => g.stats.failed += 1,
        }
        if sh.gate.load(Ordering::SeqCst) == 1 {
            let gap = elapsed.mul_f32(ratio.max(0.0)).min(Duration::from_secs(cap));
            g.gap_until[idx] = sh.clock.now() + gap;
        }
        // The key is free again, and the system may now be idle.
        sh.work_cv.notify_all();
        sh.idle_cv.notify_all();
    }
}
