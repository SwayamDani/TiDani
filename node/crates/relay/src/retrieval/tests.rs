#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::sync::{Condvar, Mutex};

use serde_json::json;

use super::*;
use crate::frames::{from_value, Inbound};
use crate::testing::{t_grant, t_retrieve, t_verifier, TestClock};

const RID: &str = "9a8b7c6d-5e4f-4a3b-8c2d-1e0f9a8b7c6d";

fn chunk(text: &str, level: &str) -> RetrievedChunk {
    from_value_chunk(
        json!({"text": text, "score": 0.5, "source": "a.md", "chunk_id": "c1", "level": level, "vertical": "text"}),
    )
}

fn from_value_chunk(v: serde_json::Value) -> RetrievedChunk {
    serde_json::from_value(v).unwrap()
}

/// Records what it was asked and answers with fixed chunks.
#[derive(Default)]
struct Fake {
    seen: Mutex<Vec<(String, Clearance, Vec<Vertical>)>>,
    results: Vec<RetrievedChunk>,
    fail: bool,
}

impl RetrievalHandler for Fake {
    fn retrieve(&self, request: &RetrieveRequest, ctx: &RetrievalContext) -> Result<RetrievalOutput, RetrievalFailure> {
        self.seen.lock().unwrap().push((request.query.clone(), ctx.level, request.verticals.clone()));
        if self.fail {
            return Err(RetrievalFailure("/home/someone/secret.pdf unreadable".into()));
        }
        Ok(RetrievalOutput { results: self.results.clone(), source_names: vec![], match_state: None })
    }
}

/// Blocks until released.
struct Gate {
    open: Mutex<bool>,
    cv: Condvar,
    started: Mutex<usize>,
}

impl Gate {
    fn new() -> Arc<Self> {
        Arc::new(Gate { open: Mutex::new(false), cv: Condvar::new(), started: Mutex::new(0) })
    }
    fn release(&self) {
        *self.open.lock().unwrap() = true;
        self.cv.notify_all();
    }
}

impl RetrievalHandler for Gate {
    fn retrieve(&self, _: &RetrieveRequest, _: &RetrievalContext) -> Result<RetrievalOutput, RetrievalFailure> {
        *self.started.lock().unwrap() += 1;
        let mut open = self.open.lock().unwrap();
        while !*open {
            open = self.cv.wait(open).unwrap();
        }
        Ok(RetrievalOutput::default())
    }
}

#[derive(Default)]
struct Log(Mutex<Vec<AccessRecord>>);

impl AccessLog for Log {
    fn record(&self, record: &AccessRecord) {
        self.0.lock().unwrap().push(record.clone());
    }
}

fn responder(
    handler: Arc<dyn RetrievalHandler>,
    configured: Option<bool>,
    pool: RetrievalPool,
    log: Arc<Log>,
) -> Responder {
    Responder::new(configured.map(t_verifier), pool, handler, log, TestClock::new())
}

fn default_pool() -> RetrievalPool {
    RetrievalPool::new(DEFAULT_WORKERS, DEFAULT_QUEUE, DEFAULT_TIMEOUT).unwrap()
}

async fn ask(r: &Responder, frame: serde_json::Value) -> AlignerRetrieveResponse {
    match Inbound::parse(&frame.to_string()) {
        Inbound::Retrieve { raw_request_id, frame } => r.answer(&raw_request_id, frame, CancelToken::default()).await,
        other => panic!("not a retrieve: {other:?}"),
    }
}

#[tokio::test]
async fn a_valid_grant_is_served_at_its_level_not_the_requests() {
    let fake = Arc::new(Fake { results: vec![chunk("ok", "B")], ..Fake::default() });
    let log = Arc::new(Log::default());
    let r = responder(fake.clone(), Some(true), default_pool(), log.clone());
    let answer = ask(&r, t_retrieve(RID, &t_grant("M"), json!({"query": "revenue", "verticals": ["text"]}))).await;
    assert!(answer.ok && answer.error.is_none() && answer.results.len() == 1);
    assert_eq!(
        *fake.seen.lock().unwrap(),
        vec![("revenue".to_string(), Clearance::parse("M").unwrap(), vec![Vertical::Text])]
    );
    let rec = log.0.lock().unwrap()[0].clone();
    assert_eq!(rec.grant_id.as_deref(), Some("jti-M"));
    assert_eq!(
        (rec.level, rec.result_count, rec.outcome),
        (Some(Clearance::parse("M").unwrap()), 1, AccessOutcome::Served)
    );
    assert_eq!(rec.verticals, vec![Vertical::Text]);
}

#[tokio::test]
async fn refusals_and_nothing_searched() {
    let cases: Vec<(Option<bool>, serde_json::Value, RefusalReason)> = vec![
        (Some(true), t_retrieve(RID, "not-a-jwt", json!({"query": "q"})), RefusalReason::GrantRejected),
        (Some(true), t_retrieve(RID, &t_grant("AZ"), json!({"query": "q"})), RefusalReason::GrantRejected),
        (Some(false), t_retrieve(RID, &t_grant("M"), json!({"query": "q"})), RefusalReason::NotConfigured),
        (None, t_retrieve(RID, &t_grant("M"), json!({"query": "q"})), RefusalReason::NotConfigured),
        (Some(true), json!({"type": "retrieve", "request_id": "x"}), RefusalReason::BadRequest),
        (Some(true), t_retrieve(RID, &t_grant("M"), json!({"query": "x".repeat(1001)})), RefusalReason::BadRequest),
        (Some(true), t_retrieve(RID, "", json!({"query": "q"})), RefusalReason::BadRequest),
        (
            Some(true),
            t_retrieve(RID, &t_grant("M"), json!({"query": "q", "clearance": "ZZ"})),
            RefusalReason::BadRequest,
        ),
    ];
    for (configured, frame, reason) in cases {
        let fake = Arc::new(Fake::default());
        let log = Arc::new(Log::default());
        let r = responder(fake.clone(), configured, default_pool(), log.clone());
        let answer = ask(&r, frame.clone()).await;
        assert_eq!((answer.ok, answer.error), (false, Some(reason)), "{frame}");
        assert!(fake.seen.lock().unwrap().is_empty(), "{frame}");
        assert_eq!(log.0.lock().unwrap()[0].outcome, AccessOutcome::Refused(reason));
    }
}

#[tokio::test]
async fn an_unreadable_id_is_answered_with_the_nil_uuid() {
    let r = responder(Arc::new(Fake::default()), Some(true), default_pool(), Arc::new(Log::default()));
    let answer = ask(&r, json!({"type": "retrieve", "request_id": "x"})).await;
    assert_eq!(answer.request_id, crate::frames::NIL_REQUEST_ID);
    let answer = ask(&r, json!({"type": "retrieve", "request_id": RID.to_uppercase()})).await;
    assert_eq!(answer.request_id, RID);
}

#[tokio::test]
async fn a_failing_handler_is_a_node_error_and_its_text_stays_here() {
    let r = responder(
        Arc::new(Fake { fail: true, ..Fake::default() }),
        Some(true),
        default_pool(),
        Arc::new(Log::default()),
    );
    let answer = ask(&r, t_retrieve(RID, &t_grant("M"), json!({"query": "q"}))).await;
    assert_eq!(answer.error, Some(RefusalReason::NodeError));
    assert!(!serde_json::to_string(&answer).unwrap().contains("secret"));
}

#[tokio::test]
async fn results_above_the_grant_are_dropped_and_the_rest_shaped() {
    let mut results = vec![chunk("above", "Z"), chunk(&"é".repeat(20_005), "B")];
    results.extend((0..60).map(|i| chunk(&format!("r{i}"), "A")));
    let mut no_source = chunk("x", "A");
    no_source.source = String::new();
    results.insert(2, no_source);
    let r =
        responder(Arc::new(Fake { results, ..Fake::default() }), Some(true), default_pool(), Arc::new(Log::default()));
    let answer = ask(&r, t_retrieve(RID, &t_grant("M"), json!({"query": "q"}))).await;
    assert!(answer.ok);
    assert_eq!(answer.results.len(), MAX_RESULTS_PER_NODE);
    assert!(answer.results.iter().all(|c| c.level <= Clearance::parse("M").unwrap()));
    assert_eq!(answer.results[0].text.chars().count(), MAX_CHUNK_CHARS);
    assert_eq!(answer.results[1].source, "unknown");
}

#[tokio::test]
async fn an_answer_the_contract_refuses_is_a_node_error() {
    let mut bad = chunk("x", "A");
    bad.chunk_id = String::new();
    let r = responder(
        Arc::new(Fake { results: vec![bad], ..Fake::default() }),
        Some(true),
        default_pool(),
        Arc::new(Log::default()),
    );
    assert_eq!(
        ask(&r, t_retrieve(RID, &t_grant("M"), json!({"query": "q"}))).await.error,
        Some(RefusalReason::NodeError)
    );
}

#[tokio::test]
async fn a_full_node_answers_busy_at_once() {
    let gate = Gate::new();
    let r = Arc::new(responder(
        gate.clone(),
        Some(true),
        RetrievalPool::new(1, 0, Duration::from_secs(5)).unwrap(),
        Arc::new(Log::default()),
    ));
    let first = {
        let r = r.clone();
        tokio::spawn(async move { ask(&r, t_retrieve(RID, &t_grant("M"), json!({"query": "q"}))).await })
    };
    while *gate.started.lock().unwrap() == 0 {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let refused = ask(&r, t_retrieve(RID, &t_grant("M"), json!({"query": "q"}))).await;
    assert_eq!(refused.error, Some(RefusalReason::Busy));
    gate.release();
    assert!(first.await.unwrap().ok);
}

#[tokio::test]
async fn work_beyond_workers_and_queue_is_refused_and_a_queued_one_waits() {
    let gate = Gate::new();
    let pool = RetrievalPool::new(1, 1, Duration::from_secs(5)).unwrap();
    let ctx = || RetrievalContext {
        request_id: RID.into(),
        level: Clearance::MIN,
        grant_id: "g".into(),
        session_id: "s".into(),
        cancel: CancelToken::default(),
    };
    let req: RetrieveRequest = serde_json::from_value(json!({"query": "q"})).unwrap();
    let a = tokio::spawn({
        let (pool, gate, req, ctx) = (pool.clone(), gate.clone(), req.clone(), ctx());
        async move { pool.run(gate, req, ctx).await }
    });
    let b = tokio::spawn({
        let (pool, gate, req, ctx) = (pool.clone(), gate.clone(), req.clone(), ctx());
        async move { pool.run(gate, req, ctx).await }
    });
    while pool.admitted() < 2 {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(pool.run(gate.clone(), req.clone(), ctx()).await, Err(PoolError::Busy));
    assert_eq!(*gate.started.lock().unwrap(), 1, "one runs, one waits");
    gate.release();
    assert!(a.await.unwrap().is_ok() && b.await.unwrap().is_ok());
    assert_eq!(pool.admitted(), 0);
}

#[tokio::test]
async fn a_retrieval_past_its_time_is_abandoned_but_holds_its_slot_until_it_ends() {
    let gate = Gate::new();
    let pool = RetrievalPool::new(1, 0, Duration::from_millis(50)).unwrap();
    let req: RetrieveRequest = serde_json::from_value(json!({"query": "q"})).unwrap();
    let cancel = CancelToken::default();
    let ctx = RetrievalContext {
        request_id: RID.into(),
        level: Clearance::MIN,
        grant_id: "g".into(),
        session_id: "s".into(),
        cancel: cancel.clone(),
    };
    assert_eq!(pool.run(gate.clone(), req.clone(), ctx.clone()).await, Err(PoolError::Timeout));
    assert!(cancel.is_cancelled(), "the handler is told nobody waits any more");
    assert_eq!(pool.admitted(), 1, "the slot is held while the work runs");
    let fresh = RetrievalContext { cancel: CancelToken::default(), ..ctx };
    assert_eq!(pool.run(gate.clone(), req, fresh).await, Err(PoolError::Busy));
    gate.release();
    for _ in 0..200 {
        if pool.admitted() == 0 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("the slot was never released");
}

#[test]
fn a_pool_needs_sensible_bounds() {
    assert!(RetrievalPool::new(0, 1, Duration::from_secs(1)).is_none());
    assert!(RetrievalPool::new(1, 0, Duration::ZERO).is_none());
    assert!(RetrievalPool::new(1, 0, Duration::from_secs(1)).is_some());
}

#[test]
fn shaping_leaves_valid_results_alone() {
    let found = RetrievalOutput {
        results: vec![chunk("t", "A")],
        source_names: vec!["a.md".into(), String::new()],
        match_state: None,
    };
    let shaped = shape(found, Clearance::MIN);
    assert_eq!(shaped.results, vec![chunk("t", "A")]);
    assert_eq!(shaped.source_names, vec!["a.md".to_string()]);
    let _ = from_value::<AlignerRetrieve>(t_retrieve(RID, "g", json!({"query": "q"}))).unwrap();
}
