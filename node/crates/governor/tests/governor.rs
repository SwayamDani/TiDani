//! End-to-end tests of the governor with fake signals and a fake clock. Waits
//! are on channels and flags, never on sleeps; the only real-time waits are
//! upper bounds that a passing test does not reach, and the 20 ms poll of a
//! slow-down gap.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, missing_docs)]

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use governor::{
    Budget, Class, Fail, FakeClock, FakeSignals, Governor, JobContext, JobSpec, Key, LedgerStatus, Outcome, Power,
    Priority, RejectReason, Report, Sample, Settings, Skip, State, Submitted, Work,
};

const LONG: Duration = Duration::from_secs(20);

struct Rig {
    gov: Arc<Governor>,
    signals: Arc<FakeSignals>,
    clock: Arc<FakeClock>,
    reports: Arc<Mutex<Vec<Report>>>,
}

fn settings(capacity: usize) -> Settings {
    let mut s = Settings { queue_capacity: capacity, ..Settings::default() };
    // Dwell times are covered by the policy's own tests; here a tick acts at once.
    s.policy.escalate_after_secs = 0;
    s.policy.relax_after_secs = 0;
    s
}

fn rig_with(workers: usize, s: Settings, lower_priority: bool) -> Rig {
    let signals = Arc::new(FakeSignals::new(Sample::calm()));
    let clock = Arc::new(FakeClock::new());
    let reports = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&reports);
    let budget = Budget {
        physical_cores: 8,
        workers,
        embed_threads: 1,
        boost_workers: workers,
        boost_embed_threads: 1,
        inter_threads: 1,
        query_threads: 1,
    };
    let gov = Governor::builder(s)
        .signals(signals.clone())
        .clock(clock.clone())
        .budget(budget)
        .observer(move |r| sink.lock().unwrap().push(r.clone()))
        .manual_ticks()
        .lower_priority(lower_priority)
        .start();
    Rig { gov: Arc::new(gov), signals, clock, reports }
}

fn rig(workers: usize, capacity: usize) -> Rig {
    rig_with(workers, settings(capacity), false)
}

impl Rig {
    fn set(&self, f: impl FnOnce(&mut Sample)) -> governor::Status {
        self.signals.update(f);
        self.gov.tick()
    }

    fn pause(&self) {
        let st = self.set(|s| s.battery_saver = Some(true));
        assert_eq!(st.state, State::Pause);
    }

    fn resume(&self) {
        let st = self.set(|s| s.battery_saver = Some(false));
        assert_eq!(st.state, State::Run);
    }

    fn submit(&self, class: Class, key: &str, p: Priority, work: Work) -> Submitted {
        self.gov.try_submit(JobSpec::new(class, key).priority(p), work).unwrap()
    }

    fn idle(&self) {
        assert!(self.gov.wait_idle(LONG), "queue did not drain: {:?}", self.gov.stats());
    }
}

/// A job that tells when it started and then waits to be released.
fn gated() -> (Work, Receiver<()>, Sender<()>) {
    let (started_tx, started_rx) = channel();
    let (release_tx, release_rx) = channel::<()>();
    let work: Work = Box::new(move |_| {
        let _ = started_tx.send(());
        let _ = release_rx.recv();
        Outcome::Done
    });
    (work, started_rx, release_tx)
}

fn recorder(log: &Arc<Mutex<Vec<String>>>, name: &str) -> Work {
    let (log, name) = (Arc::clone(log), name.to_string());
    Box::new(move |_| {
        log.lock().unwrap().push(name);
        Outcome::Done
    })
}

#[test]
fn back_pressure_try_submit_reports_full_and_returns_the_work() {
    let r = rig(1, 2);
    let (work, started, release) = gated();
    r.submit(Class::IndexFile, "running", Priority::Normal, work);
    started.recv_timeout(LONG).unwrap();
    // The running job no longer counts against capacity: two more fit.
    let log = Arc::new(Mutex::new(Vec::new()));
    r.submit(Class::IndexFile, "a", Priority::Normal, recorder(&log, "a"));
    r.submit(Class::IndexFile, "b", Priority::Normal, recorder(&log, "b"));
    let err = r.gov.try_submit(JobSpec::new(Class::IndexFile, "c"), recorder(&log, "c")).unwrap_err();
    assert_eq!(err.reason, RejectReason::Full);
    assert_eq!(r.gov.stats().rejected_full, 1);
    // A bounded wait gives up too.
    let err = r.gov.submit(JobSpec::new(Class::IndexFile, "c"), err.work, Some(Duration::from_millis(30))).unwrap_err();
    assert_eq!(err.reason, RejectReason::Full);
    // A duplicate of a waiting job needs no space.
    assert_eq!(
        r.gov.try_submit(JobSpec::new(Class::IndexFile, "a"), recorder(&log, "a2")).unwrap(),
        Submitted::Coalesced
    );
    // The refused work can be retried once there is room.
    release.send(()).unwrap();
    r.idle();
    assert_eq!(r.gov.try_submit(JobSpec::new(Class::IndexFile, "c"), err.work).unwrap(), Submitted::Queued);
    r.idle();
    assert_eq!(*log.lock().unwrap(), ["a2", "b", "c"]);
}

#[test]
fn back_pressure_blocking_submit_waits_for_space() {
    let r = rig(1, 1);
    let (work, started, release) = gated();
    r.submit(Class::IndexFile, "running", Priority::Normal, work);
    started.recv_timeout(LONG).unwrap();
    let log = Arc::new(Mutex::new(Vec::new()));
    r.submit(Class::IndexFile, "fills", Priority::Normal, recorder(&log, "fills"));

    let returned = Arc::new(AtomicBool::new(false));
    let producer = {
        let (gov, flag, log) = (Arc::clone(&r.gov), Arc::clone(&returned), Arc::clone(&log));
        std::thread::spawn(move || {
            let out = gov.submit(JobSpec::new(Class::IndexFile, "blocked"), recorder(&log, "blocked"), None);
            flag.store(true, Ordering::SeqCst);
            out.is_ok()
        })
    };
    // Still queue-full: the producer cannot have returned.
    assert!(!returned.load(Ordering::SeqCst));
    assert_eq!(r.gov.stats().queued, 1);
    release.send(()).unwrap();
    assert!(producer.join().unwrap());
    r.idle();
    assert_eq!(*log.lock().unwrap(), ["fills", "blocked"]);
}

#[test]
fn a_worker_may_not_wait_for_queue_space() {
    let r = rig(1, 1);
    let (tx, rx) = channel();
    let gov = Arc::clone(&r.gov);
    r.submit(
        Class::Reconcile,
        "scan",
        Priority::Normal,
        Box::new(move |_| {
            let res = gov.submit(JobSpec::new(Class::IndexFile, "x"), Box::new(|_| Outcome::Done), None);
            let _ = tx.send(res.err().map(|e| e.reason));
            // The non-blocking form is allowed.
            let _ = gov.try_submit(JobSpec::new(Class::IndexFile, "y"), Box::new(|_| Outcome::Done));
            Outcome::Done
        }),
    );
    assert_eq!(rx.recv_timeout(LONG).unwrap(), Some(RejectReason::WouldDeadlock));
    r.idle();
    assert_eq!(r.gov.stats().done, 2);
}

#[test]
fn duplicate_submissions_coalesce_to_the_latest() {
    let r = rig(1, 10);
    r.pause();
    let log = Arc::new(Mutex::new(Vec::new()));
    assert_eq!(r.gov.try_submit(JobSpec::new(Class::IndexFile, "f"), recorder(&log, "v1")).unwrap(), Submitted::Queued);
    assert_eq!(
        r.gov.try_submit(JobSpec::new(Class::IndexFile, "f"), recorder(&log, "v2")).unwrap(),
        Submitted::Coalesced
    );
    assert_eq!(
        r.gov.try_submit(JobSpec::new(Class::IndexFile, "f"), recorder(&log, "v3")).unwrap(),
        Submitted::Coalesced
    );
    assert_eq!(r.gov.stats().queued, 1);
    assert_eq!(r.gov.stats().coalesced, 2);
    r.resume();
    r.idle();
    assert_eq!(*log.lock().unwrap(), ["v3"]);
}

#[test]
fn cancel_removes_waiting_jobs_of_every_class() {
    let r = rig(1, 10);
    r.pause();
    let log = Arc::new(Mutex::new(Vec::new()));
    r.submit(Class::IndexFile, "gone", Priority::Normal, recorder(&log, "index"));
    r.submit(Class::ReEmbed, "gone", Priority::Normal, recorder(&log, "reembed"));
    r.submit(Class::IndexFile, "stays", Priority::Normal, recorder(&log, "stays"));
    let c = r.gov.cancel(&Key::new("gone"));
    assert_eq!((c.queued, c.running), (2, 0));
    assert_eq!(r.gov.cancel(&Key::new("gone")).queued, 0);
    let one = r.gov.cancel_job(Class::IndexFile, &Key::new("stays"));
    assert_eq!(one.queued, 1);
    r.submit(Class::IndexFile, "stays", Priority::Normal, recorder(&log, "stays-again"));
    r.resume();
    r.idle();
    assert_eq!(*log.lock().unwrap(), ["stays-again"]);
    assert_eq!(r.gov.stats().cancelled, 3);
}

#[test]
fn cancelling_a_running_job_signals_it_and_it_stops_at_its_checkpoint() {
    let r = rig(1, 10);
    let (started_tx, started_rx) = channel();
    r.submit(
        Class::IndexFile,
        "f",
        Priority::Normal,
        Box::new(move |ctx: &mut JobContext| {
            let _ = started_tx.send(());
            // Loop until told to stop; in real use each pass is a chunk.
            while ctx.check().is_ok() {
                std::thread::yield_now();
            }
            Outcome::from_result(ctx.check())
        }),
    );
    started_rx.recv_timeout(LONG).unwrap();
    assert_eq!(r.gov.cancel(&Key::new("f")).running, 1);
    r.idle();
    assert_eq!(r.reports.lock().unwrap()[0].outcome, Outcome::Cancelled);
    assert_eq!(r.gov.stats().cancelled, 1);
}

#[test]
fn a_superseding_submission_cancels_the_running_duplicate_and_runs_after_it() {
    let r = rig(2, 10);
    let (started_tx, started_rx) = channel();
    let order = Arc::new(Mutex::new(Vec::new()));
    let o1 = Arc::clone(&order);
    r.gov
        .try_submit(
            JobSpec::new(Class::IndexFile, "f").supersede_running(),
            Box::new(move |ctx: &mut JobContext| {
                let _ = started_tx.send(());
                while ctx.check().is_ok() {
                    std::thread::yield_now();
                }
                o1.lock().unwrap().push("old stopped");
                Outcome::Cancelled
            }),
        )
        .unwrap();
    started_rx.recv_timeout(LONG).unwrap();
    let o2 = Arc::clone(&order);
    r.gov
        .try_submit(
            JobSpec::new(Class::IndexFile, "f").supersede_running(),
            Box::new(move |_| {
                o2.lock().unwrap().push("new ran");
                Outcome::Done
            }),
        )
        .unwrap();
    r.idle();
    // Two workers, but the same file is never worked on twice at once.
    assert_eq!(*order.lock().unwrap(), ["old stopped", "new ran"]);
}

#[test]
fn the_same_key_never_runs_twice_at_once_but_other_keys_proceed() {
    let r = rig(2, 10);
    let (a, a_started, a_release) = gated();
    r.submit(Class::IndexFile, "k", Priority::Normal, a);
    a_started.recv_timeout(LONG).unwrap();
    let log = Arc::new(Mutex::new(Vec::new()));
    r.submit(Class::ReEmbed, "k", Priority::Normal, recorder(&log, "same key"));
    r.submit(Class::Compact, "other", Priority::Normal, recorder(&log, "other key"));
    // The second worker takes the other key; the same-key job waits.
    for _ in 0..2000 {
        if log.lock().unwrap().len() == 1 {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(*log.lock().unwrap(), ["other key"]);
    a_release.send(()).unwrap();
    r.idle();
    assert_eq!(*log.lock().unwrap(), ["other key", "same key"]);
}

#[test]
fn jobs_run_in_priority_order_with_fifo_inside_a_tier() {
    let r = rig(1, 10);
    r.pause();
    let log = Arc::new(Mutex::new(Vec::new()));
    r.submit(Class::Compact, "low", Priority::Low, recorder(&log, "low"));
    r.submit(Class::IndexFile, "n1", Priority::Normal, recorder(&log, "n1"));
    r.submit(Class::IndexFile, "n2", Priority::Normal, recorder(&log, "n2"));
    r.submit(Class::IndexFile, "high", Priority::High, recorder(&log, "high"));
    r.resume();
    r.idle();
    assert_eq!(*log.lock().unwrap(), ["high", "n1", "n2", "low"]);
}

#[test]
fn shutdown_lets_the_running_job_finish_and_drops_the_rest() {
    let r = rig(1, 10);
    let finished = Arc::new(AtomicBool::new(false));
    let (started_tx, started_rx) = channel();
    let (release_tx, release_rx) = channel::<()>();
    let f = Arc::clone(&finished);
    r.submit(
        Class::IndexFile,
        "running",
        Priority::Normal,
        Box::new(move |_| {
            let _ = started_tx.send(());
            let _ = release_rx.recv();
            // The "transaction" completes even though shutdown was requested.
            f.store(true, Ordering::SeqCst);
            Outcome::Done
        }),
    );
    started_rx.recv_timeout(LONG).unwrap();
    let ran = Arc::new(AtomicUsize::new(0));
    for i in 0..3 {
        let ran = Arc::clone(&ran);
        r.submit(
            Class::IndexFile,
            &format!("queued{i}"),
            Priority::Normal,
            Box::new(move |_| {
                ran.fetch_add(1, Ordering::SeqCst);
                Outcome::Done
            }),
        );
    }
    let gov = Arc::clone(&r.gov);
    let stopper = std::thread::spawn(move || gov.shutdown());
    // New work is refused as soon as shutdown has begun.
    let mut refused = None;
    for _ in 0..20_000 {
        match r.gov.try_submit(JobSpec::new(Class::IndexFile, "late"), Box::new(|_| Outcome::Done)) {
            Err(e) => {
                refused = Some(e.reason);
                break;
            }
            Ok(_) => std::thread::yield_now(),
        }
    }
    assert_eq!(refused, Some(RejectReason::Closed));
    assert!(!finished.load(Ordering::SeqCst), "shutdown returned before the job finished");
    release_tx.send(()).unwrap();
    let report = stopper.join().unwrap();
    assert!(finished.load(Ordering::SeqCst));
    assert!(report.discarded >= 3);
    assert_eq!(ran.load(Ordering::SeqCst), 0);
    assert_eq!(r.gov.stats().done, 1);
}

#[test]
fn pause_stops_new_jobs_but_not_the_running_one() {
    let r = rig(1, 10);
    let (work, started, release) = gated();
    r.submit(Class::IndexFile, "running", Priority::Normal, work);
    started.recv_timeout(LONG).unwrap();
    let log = Arc::new(Mutex::new(Vec::new()));
    r.submit(Class::IndexFile, "next", Priority::Normal, recorder(&log, "next"));
    r.pause();
    release.send(()).unwrap();
    // The running job finishes; the next stays queued while paused.
    for _ in 0..5000 {
        if r.gov.stats().done == 1 {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(r.gov.stats().done, 1);
    assert!(!r.gov.wait_idle(Duration::from_millis(50)));
    assert!(log.lock().unwrap().is_empty());
    assert_eq!(r.gov.stats().queued, 1);
    r.resume();
    r.idle();
    assert_eq!(*log.lock().unwrap(), ["next"]);
}

#[test]
fn slow_state_uses_one_worker() {
    let r = rig(2, 10);
    r.set(|s| s.power = Power::Battery { percent: Some(80) });
    assert_eq!(r.gov.status().state, State::Slow);
    let (a, a_started, a_release) = gated();
    let (b, b_started, b_release) = gated();
    r.submit(Class::IndexFile, "a", Priority::Normal, a);
    r.submit(Class::IndexFile, "b", Priority::Normal, b);
    a_started.recv_timeout(LONG).unwrap();
    // The second worker may not start b while slowed.
    assert!(!r.gov.wait_idle(Duration::from_millis(50)));
    assert!(b_started.try_recv().is_err());
    assert_eq!(r.gov.stats().running, 1);
    // Back on mains, the second worker takes it at once, with a still running.
    r.set(|s| s.power = Power::Ac);
    b_started.recv_timeout(LONG).unwrap();
    a_release.send(()).unwrap();
    b_release.send(()).unwrap();
    r.idle();
}

#[test]
fn slow_state_leaves_a_gap_after_each_job() {
    let r = rig(1, 10);
    r.set(|s| s.power = Power::Battery { percent: Some(80) });
    let clock = Arc::clone(&r.clock);
    // The job "takes" 2 s of fake time.
    r.submit(
        Class::IndexFile,
        "first",
        Priority::Normal,
        Box::new(move |_| {
            clock.advance(Duration::from_secs(2));
            Outcome::Done
        }),
    );
    for _ in 0..5000 {
        if r.gov.stats().done == 1 {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    let log = Arc::new(Mutex::new(Vec::new()));
    r.submit(Class::IndexFile, "second", Priority::Normal, recorder(&log, "second"));
    assert!(!r.gov.wait_idle(Duration::from_millis(80)), "ran inside the gap");
    r.clock.advance(Duration::from_millis(1999));
    assert!(!r.gov.wait_idle(Duration::from_millis(80)), "ran inside the gap");
    r.clock.advance(Duration::from_millis(1));
    r.idle();
    assert_eq!(*log.lock().unwrap(), ["second"]);
}

#[test]
fn status_reports_state_and_reason_for_the_api() {
    let r = rig(1, 10);
    assert_eq!(r.gov.status().text(), "running");
    r.set(|s| s.power = Power::Battery { percent: Some(80) });
    assert_eq!(r.gov.status().text(), "slowed: on battery");
    r.set(|s| s.battery_saver = Some(true));
    assert_eq!(r.gov.status().text(), "paused: battery saver is on");
    assert_eq!(r.gov.last_sample().battery_saver, Some(true));
}

#[test]
fn owner_override_pauses_and_forces_run_without_a_tick() {
    let r = rig(1, 10);
    let st = r.gov.pause_now();
    assert_eq!((st.state, st.owner_override), (State::Pause, true));
    let log = Arc::new(Mutex::new(Vec::new()));
    r.submit(Class::IndexFile, "a", Priority::Normal, recorder(&log, "a"));
    assert!(!r.gov.wait_idle(Duration::from_millis(50)));

    r.set(|s| s.battery_saver = Some(true));
    let st = r.gov.run_now(Some(Duration::from_secs(60)));
    assert_eq!((st.state, st.owner_override), (State::Run, true));
    r.idle();
    assert_eq!(*log.lock().unwrap(), ["a"]);

    // The override expires on the governor's clock and the saver pauses again.
    r.clock.advance(Duration::from_secs(61));
    assert_eq!(r.gov.tick().state, State::Pause);
    assert!(!r.gov.status().owner_override);
    r.gov.run_now(None);
    r.clock.advance(Duration::from_secs(10_000));
    assert_eq!(r.gov.tick().state, State::Run);
    assert_eq!(r.gov.clear_override().state, State::Pause);
}

#[test]
fn oversized_work_is_skipped_with_a_ledger_reason() {
    let mut s = settings(10);
    s.limits.memory_bytes = 1000;
    let r = rig_with(1, s, false);
    r.submit(
        Class::IndexFile,
        "big",
        Priority::Normal,
        Box::new(|ctx: &mut JobContext| {
            // Streaming in batches stays under the ceiling...
            for _ in 0..5 {
                if let Err(e) = ctx.reserve(600) {
                    return e.into();
                }
                ctx.release(600);
            }
            // ...but holding the whole file does not.
            Outcome::from_result(ctx.reserve(600).and_then(|()| ctx.reserve(600)))
        }),
    );
    r.idle();
    let reports = r.reports.lock().unwrap();
    assert_eq!(reports[0].outcome, Outcome::Skipped(Skip::TooLarge { needed: 1200, limit: 1000 }));
    assert_eq!(reports[0].outcome.ledger(), Some((LedgerStatus::Skipped, "too_large".to_string())));
    assert_eq!(r.gov.stats().skipped, 1);
}

#[test]
fn a_job_past_its_time_limit_stops_with_a_timeout_failure() {
    let mut s = settings(10);
    s.limits.timeout_secs = 30;
    let r = rig_with(1, s, false);
    let clock = Arc::clone(&r.clock);
    r.submit(
        Class::IndexFile,
        "slow",
        Priority::Normal,
        Box::new(move |ctx: &mut JobContext| {
            assert!(ctx.check().is_ok());
            clock.advance(Duration::from_secs(30));
            Outcome::from_result(ctx.check())
        }),
    );
    r.idle();
    let reports = r.reports.lock().unwrap();
    assert_eq!(reports[0].outcome, Outcome::Failed(Fail::TimedOut { limit: Duration::from_secs(30) }));
    assert_eq!(reports[0].outcome.ledger(), Some((LedgerStatus::Failed, "timeout".to_string())));
    assert!(!reports[0].overran, "it noticed, so it did not overrun");
    assert_eq!(reports[0].elapsed, Duration::from_secs(30));
}

#[test]
fn a_job_that_never_checks_is_reported_as_overrunning() {
    let mut s = settings(10);
    s.limits.timeout_secs = 30;
    let r = rig_with(1, s, false);
    let clock = Arc::clone(&r.clock);
    r.submit(
        Class::IndexFile,
        "oblivious",
        Priority::Normal,
        Box::new(move |_| {
            clock.advance(Duration::from_secs(31));
            Outcome::Done
        }),
    );
    r.idle();
    let reports = r.reports.lock().unwrap();
    assert_eq!(reports[0].outcome, Outcome::Done);
    assert!(reports[0].overran);
}

#[test]
fn a_panicking_job_fails_without_killing_the_worker() {
    let r = rig(1, 10);
    r.submit(Class::IndexFile, "bad", Priority::Normal, Box::new(|_| std::panic::panic_any("boom".to_string())));
    let log = Arc::new(Mutex::new(Vec::new()));
    r.submit(Class::IndexFile, "good", Priority::Normal, recorder(&log, "good"));
    r.idle();
    assert_eq!(*log.lock().unwrap(), ["good"]);
    let reports = r.reports.lock().unwrap();
    assert_eq!(reports[0].outcome, Outcome::Failed(Fail::Panicked("boom".into())));
    assert_eq!(r.gov.stats().failed, 1);
}

fn boost_rig(workers: usize, boost_workers: usize) -> Rig {
    let signals = Arc::new(FakeSignals::new(Sample::calm()));
    let clock = Arc::new(FakeClock::new());
    let reports = Arc::new(Mutex::new(Vec::new()));
    let budget = Budget {
        physical_cores: 8,
        workers,
        embed_threads: 1,
        boost_workers,
        boost_embed_threads: 3,
        inter_threads: 1,
        query_threads: 2,
    };
    let gov = Governor::builder(settings(10))
        .signals(signals.clone())
        .clock(clock.clone())
        .budget(budget)
        .manual_ticks()
        .lower_priority(false)
        .start();
    Rig { gov: Arc::new(gov), signals, clock, reports }
}

/// Submits `n` gated jobs and returns how many start within a short wait.
fn started_of(r: &Rig, n: usize, tag: &str) -> (usize, Vec<Sender<()>>) {
    let mut starts = Vec::new();
    let mut releases = Vec::new();
    for i in 0..n {
        let (work, started, release) = gated();
        r.submit(Class::IndexFile, &format!("{tag}{i}"), Priority::Normal, work);
        starts.push(started);
        releases.push(release);
    }
    std::thread::sleep(Duration::from_millis(300));
    (starts.iter().filter(|s| s.try_recv().is_ok()).count(), releases)
}

#[test]
fn idle_and_plugged_in_runs_more_workers_and_drops_back_when_the_owner_returns() {
    let r = boost_rig(1, 3);
    // Calm sample is idle for an hour on mains: boosted.
    let st = r.gov.tick();
    assert!(st.boosted && r.gov.boosted());
    assert_eq!((r.gov.workers_allowed(), r.gov.embed_threads()), (3, 3));
    let (n, releases) = started_of(&r, 5, "a");
    assert_eq!(n, 3, "three workers take jobs while boosted");

    // The owner returns: the cap drops at once, so freed workers take nothing more
    // than the normal one while the three running jobs finish.
    let st = r.set(|s| s.user_idle = Some(Duration::from_secs(1)));
    assert!(!st.boosted);
    assert_eq!((r.gov.workers_allowed(), r.gov.embed_threads()), (1, 1));
    drop(releases);
    r.idle();
}

#[test]
fn without_the_boost_only_the_normal_workers_start_and_battery_ends_it() {
    let r = boost_rig(1, 3);
    r.set(|s| s.power = governor::Power::Battery { percent: Some(90) });
    // On battery the policy slows (one worker), certainly not three.
    let (n, releases) = started_of(&r, 4, "b");
    assert_eq!(n, 1);
    assert!(!r.gov.boosted());
    // Plugged in and idle again: the boost returns and the others start.
    r.set(|s| s.power = governor::Power::Ac);
    assert!(r.gov.boosted());
    std::thread::sleep(Duration::from_millis(300));
    drop(releases);
    r.idle();
}

#[test]
fn the_budget_is_what_the_host_reads_for_embed_options() {
    let r = rig(3, 10);
    let b = r.gov.budget();
    assert_eq!((b.workers, b.embed_threads, b.inter_threads), (3, 1, 1));
}

#[cfg(target_os = "linux")]
#[test]
fn workers_really_run_at_background_priority_and_so_do_threads_they_start() {
    use governor::priority::kernel_state;
    let r = rig_with(1, settings(10), true);
    let (tx, rx) = channel();
    let normal = kernel_state().unwrap();
    r.submit(
        Class::IndexFile,
        "probe",
        Priority::Normal,
        Box::new(move |_| {
            let mine = kernel_state();
            // Like ONNX Runtime creating its pool while the model loads in a job.
            let child = std::thread::spawn(kernel_state).join().ok().flatten();
            let _ = tx.send((mine, child));
            Outcome::Done
        }),
    );
    let (mine, child) = rx.recv_timeout(LONG).unwrap();
    let (mine, child) = (mine.unwrap(), child.unwrap());
    assert_eq!(normal.sched_policy, libc_sched_other());
    assert_eq!(mine.sched_policy, libc_sched_idle());
    assert_eq!(child.sched_policy, libc_sched_idle());
    let applied = r.gov.worker_priorities()[0].expect("worker lowered its priority");
    assert!(applied.cpu);
    if applied.io {
        assert_eq!((mine.io_class, child.io_class), (3, 3));
    }
    // The thread that runs this test (a "query" thread) is untouched.
    assert_eq!(kernel_state().unwrap(), normal);
    r.idle();
}

#[cfg(target_os = "linux")]
fn libc_sched_other() -> i32 {
    0
}

#[cfg(target_os = "linux")]
fn libc_sched_idle() -> i32 {
    5
}

#[test]
fn a_job_submitted_while_extra_boost_workers_sleep_is_never_stranded() {
    // Four worker threads exist (the boost budget) but only one may take jobs while not boosted.
    // A submit must wake a worker that may run it: waking one of the three that may not used to
    // strand the job in the queue until something else woke every worker (SWA-51).
    let r = boost_rig(1, 4);
    let st = r.set(|s| s.user_idle = Some(Duration::from_secs(1)));
    assert!(!st.boosted);
    assert_eq!(r.gov.workers_allowed(), 1);
    for i in 0..200 {
        r.submit(Class::IndexFile, &format!("s{i}"), Priority::Normal, Box::new(|_| Outcome::Done));
        assert!(r.gov.wait_idle(Duration::from_secs(2)), "job {i} was stranded in the queue");
    }
}
