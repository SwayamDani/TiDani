//! Answering one `retrieve` frame: verify its grant, run it within the node's bounds, shape
//! the results for the wire, record it locally. Ports `AlignRelayClient.answer`,
//! `relay/pool.py` and the relay-layer result rules of `relay/retrieval.py`.
//!
//! The search itself is behind [`RetrievalHandler`], which the `retrieve` crate implements;
//! this crate does not depend on the index or the embedder.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::Semaphore;

use crate::clearance::Clearance;
use crate::clock::Clock;
use crate::frames::{
    AlignerRetrieve, AlignerRetrieveResponse, FrameError, MatchState, Mode, RefusalReason, RetrieveRequest,
    RetrievedChunk, Tag, Vertical, V2,
};
use crate::grants::{GrantError, GrantVerifier};
use crate::limits::{MAX_CHUNK_CHARS, MAX_RESULTS_PER_NODE, MAX_SOURCES_PER_NODE, MAX_SOURCE_NAME_CHARS};

/// Set when nobody will read a retrieval's answer any more: it ran past its time, or the
/// connection it came on closed. Handlers may check it to stop early; nothing forces them.
#[derive(Debug, Clone, Default)]
pub struct CancelToken(Arc<AtomicBool>);

impl CancelToken {
    /// Whether the retrieval should stop.
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }

    /// Ask it to stop.
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// What a handler is told besides the request: the only level it may read at comes from the
/// verified grant, never from the request.
#[derive(Debug, Clone)]
pub struct RetrievalContext {
    /// The request's id.
    pub request_id: String,
    /// The grant's level: nothing above it may be returned.
    pub level: Clearance,
    /// The grant's id (`jti`).
    pub grant_id: String,
    /// The session the grant was issued for.
    pub session_id: String,
    /// Set when the answer is no longer wanted.
    pub cancel: CancelToken,
}

/// What a handler found.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RetrievalOutput {
    /// Chunks (search, schema and sql modes). Each carries the level its content has.
    pub results: Vec<RetrievedChunk>,
    /// Document names (sources mode).
    pub source_names: Vec<String>,
    /// The verdict on a search, when the handler has one (`None`: unknown, or another mode).
    pub match_state: Option<MatchState>,
}

/// A retrieval that failed. Its text stays on the node: the answer says only `node_error`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("retrieval failed: {0}")]
pub struct RetrievalFailure(pub String);

/// Runs one retrieval, synchronously, on a worker thread of its own. Implemented by the
/// `retrieve` crate. `request.verticals` says which verticals to search, `ctx.level` the
/// level to filter at.
pub trait RetrievalHandler: Send + Sync + 'static {
    /// Search for `request` at `ctx.level`.
    fn retrieve(&self, request: &RetrieveRequest, ctx: &RetrievalContext) -> Result<RetrievalOutput, RetrievalFailure>;
}

/// The outcome of one retrieve frame, for the access log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccessOutcome {
    /// Answered with results.
    Served,
    /// Refused, and why.
    Refused(RefusalReason),
}

/// One retrieval as the node records it locally (RFC 0002 §10): never sent anywhere.
#[derive(Debug, Clone, PartialEq)]
pub struct AccessRecord {
    /// When it was answered (Unix seconds).
    pub at_unix: f64,
    /// The request's id as answered (the nil UUID for an unreadable one).
    pub request_id: String,
    /// The grant's id, once the grant verified.
    pub grant_id: Option<String>,
    /// The grant's level, once it verified.
    pub level: Option<Clearance>,
    /// The mode, when the frame was readable.
    pub mode: Option<Mode>,
    /// The verticals asked for, when the frame was readable.
    pub verticals: Vec<Vertical>,
    /// Results returned.
    pub result_count: usize,
    /// Document names returned.
    pub source_count: usize,
    /// Served or refused.
    pub outcome: AccessOutcome,
}

/// Where every retrieval is recorded.
pub trait AccessLog: Send + Sync {
    /// Record one retrieval. Must not block for long: it runs on the relay's task.
    fn record(&self, record: &AccessRecord);
}

/// An access log that keeps nothing.
#[derive(Debug, Default)]
pub struct NoAccessLog;

impl AccessLog for NoAccessLog {
    fn record(&self, _: &AccessRecord) {}
}

/// Why the pool did not return an answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PoolError {
    /// Every worker is busy and the queue is full.
    Busy,
    /// It ran past its time limit.
    Timeout,
    /// The handler failed (or panicked).
    Failed(String),
}

/// How much retrieval work this machine takes on at once (`relay/pool.py`).
///
/// At most `workers` run at once, each on a blocking thread; at most `queue` more wait; one
/// beyond that is refused at once as busy. Each has `timeout` from admission. Past it the
/// answer is `node_error` and the retrieval's [`CancelToken`] is set; a handler that ignores
/// it keeps its worker slot, and its place in the admission count, until it returns.
#[derive(Debug, Clone)]
pub struct RetrievalPool {
    workers: Arc<Semaphore>,
    admitted: Arc<AtomicUsize>,
    capacity: usize,
    timeout: Duration,
}

/// The pool's defaults (`config.py`: 4 workers, a queue of 8, 25 s).
pub const DEFAULT_WORKERS: usize = 4;
/// See [`DEFAULT_WORKERS`].
pub const DEFAULT_QUEUE: usize = 8;
/// See [`DEFAULT_WORKERS`]; a little under the cloud's own limit.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(25);

struct Admission(Arc<AtomicUsize>);

impl Drop for Admission {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl RetrievalPool {
    /// A pool; `None` unless `workers ≥ 1` and the timeout is positive.
    pub fn new(workers: usize, queue: usize, timeout: Duration) -> Option<Self> {
        if workers < 1 || timeout.is_zero() {
            return None;
        }
        Some(RetrievalPool {
            workers: Arc::new(Semaphore::new(workers)),
            admitted: Arc::new(AtomicUsize::new(0)),
            capacity: workers + queue,
            timeout,
        })
    }

    /// Retrievals running or waiting.
    pub fn admitted(&self) -> usize {
        self.admitted.load(Ordering::SeqCst)
    }

    fn admit(&self) -> Option<Admission> {
        // A compare-exchange loop rather than `fetch_update`, which newer stable
        // Rust deprecates in favour of `try_update` (absent from older toolchains).
        let mut n = self.admitted.load(Ordering::SeqCst);
        loop {
            if n >= self.capacity {
                return None;
            }
            match self.admitted.compare_exchange_weak(n, n + 1, Ordering::SeqCst, Ordering::SeqCst) {
                Ok(_) => return Some(Admission(self.admitted.clone())),
                Err(current) => n = current,
            }
        }
    }

    /// Run `handler` for `request` within the pool's bounds.
    pub async fn run(
        &self,
        handler: Arc<dyn RetrievalHandler>,
        request: RetrieveRequest,
        ctx: RetrievalContext,
    ) -> Result<RetrievalOutput, PoolError> {
        let admission = self.admit().ok_or(PoolError::Busy)?;
        let cancel = ctx.cancel.clone();
        let workers = self.workers.clone();
        let work = async move {
            let permit = workers.acquire_owned().await.map_err(|_| PoolError::Failed("pool closed".into()))?;
            let job = tokio::task::spawn_blocking(move || {
                // Held until the work itself ends, not until someone stops waiting for it.
                let (_permit, _admission) = (permit, admission);
                if ctx.cancel.is_cancelled() {
                    return Err(RetrievalFailure("cancelled before it started".into()));
                }
                handler.retrieve(&request, &ctx)
            });
            match job.await {
                Ok(Ok(found)) => Ok(found),
                Ok(Err(failure)) => Err(PoolError::Failed(failure.0)),
                Err(_) => Err(PoolError::Failed("the handler panicked".into())),
            }
        };
        match tokio::time::timeout(self.timeout, work).await {
            Ok(outcome) => outcome,
            Err(_) => {
                cancel.cancel();
                Err(PoolError::Timeout)
            }
        }
    }
}

fn truncate(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((at, _)) => text[..at].to_string(),
        None => text.to_string(),
    }
}

/// The wire rules `relay/retrieval.py` applies to what the pipelines found: text and source
/// names cut to the contract's lengths (an empty source is `unknown`), anything above the
/// grant's level dropped (a second check on the handler's own filter, logged as an error),
/// then at most [`MAX_RESULTS_PER_NODE`] results and [`MAX_SOURCES_PER_NODE`] names.
pub fn shape(found: RetrievalOutput, level: Clearance) -> RetrievalOutput {
    let total = found.results.len();
    let results: Vec<RetrievedChunk> = found
        .results
        .into_iter()
        .filter(|c| c.level <= level)
        .map(|mut c| {
            c.text = truncate(&c.text, MAX_CHUNK_CHARS);
            c.source =
                if c.source.is_empty() { "unknown".to_string() } else { truncate(&c.source, MAX_SOURCE_NAME_CHARS) };
            c
        })
        .collect();
    if results.len() < total {
        tracing::error!(dropped = total - results.len(), "retrieval: result(s) above the grant's level dropped");
    }
    let mut results = results;
    results.truncate(MAX_RESULTS_PER_NODE);
    let mut source_names: Vec<String> =
        found.source_names.iter().filter(|s| !s.is_empty()).map(|s| truncate(s, MAX_SOURCE_NAME_CHARS)).collect();
    source_names.truncate(MAX_SOURCES_PER_NODE);
    // A match or weak answer left with no results (all dropped above) has nothing to give: it
    // says no_match, never a state about what the caller may not see. A no_match with results
    // is a handler's mistake: unknown.
    let match_state = match found.match_state {
        Some(MatchState::Match | MatchState::Weak) if results.is_empty() => Some(MatchState::NoMatch),
        Some(MatchState::NoMatch) if !results.is_empty() || !source_names.is_empty() => None,
        other => other,
    };
    RetrievalOutput { results, source_names, match_state }
}

/// Answers retrieve frames: the grant, the pool, the handler, the access log.
pub struct Responder {
    verifier: Option<Arc<GrantVerifier>>,
    pool: RetrievalPool,
    handler: Arc<dyn RetrievalHandler>,
    access: Arc<dyn AccessLog>,
    clock: Arc<dyn Clock>,
}

impl std::fmt::Debug for Responder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Responder").field("verifier", &self.verifier).field("pool", &self.pool).finish()
    }
}

impl Responder {
    /// A responder. Without a verifier (the node has no registered identity) every retrieval
    /// is refused as `not_configured`.
    pub fn new(
        verifier: Option<Arc<GrantVerifier>>,
        pool: RetrievalPool,
        handler: Arc<dyn RetrievalHandler>,
        access: Arc<dyn AccessLog>,
        clock: Arc<dyn Clock>,
    ) -> Self {
        Responder { verifier, pool, handler, access, clock }
    }

    /// The grant verifier, if the node has an identity.
    pub fn verifier(&self) -> Option<&Arc<GrantVerifier>> {
        self.verifier.as_ref()
    }

    /// Verify one retrieval's grant, then run it at the grant's level. Never fails: every
    /// problem is a refusal. `cancel` is set by the caller if the connection goes.
    pub async fn answer(
        &self,
        raw_request_id: &str,
        frame: Result<Box<AlignerRetrieve>, FrameError>,
        cancel: CancelToken,
    ) -> AlignerRetrieveResponse {
        let mut record = AccessRecord {
            at_unix: 0.0,
            request_id: String::new(),
            grant_id: None,
            level: None,
            mode: None,
            verticals: Vec::new(),
            result_count: 0,
            source_count: 0,
            outcome: AccessOutcome::Served,
        };
        let response = self.decide(raw_request_id, frame, cancel, &mut record).await;
        record.at_unix = self.clock.unix();
        record.request_id = response.request_id.clone();
        record.result_count = response.results.len();
        record.source_count = response.source_names.len();
        record.outcome = match response.error {
            None => AccessOutcome::Served,
            Some(reason) => AccessOutcome::Refused(reason),
        };
        self.access.record(&record);
        response
    }

    async fn decide(
        &self,
        raw_request_id: &str,
        frame: Result<Box<AlignerRetrieve>, FrameError>,
        cancel: CancelToken,
        record: &mut AccessRecord,
    ) -> AlignerRetrieveResponse {
        let retrieve = match frame {
            Ok(r) => *r,
            Err(_) => {
                tracing::warn!("relay: unreadable retrieve refused");
                return AlignerRetrieveResponse::refusal(raw_request_id, RefusalReason::BadRequest);
            }
        };
        record.mode = Some(retrieve.payload.mode);
        record.verticals = retrieve.payload.verticals.clone();
        let id = retrieve.request_id.clone();
        let Some(verifier) = &self.verifier else {
            tracing::warn!("relay: retrieve refused: this node has no registered identity");
            return AlignerRetrieveResponse::refusal(&id, RefusalReason::NotConfigured);
        };
        let claims = match verifier.verify(&retrieve.grant).await {
            Ok(c) => c,
            Err(GrantError::NotConfigured(_)) => {
                return AlignerRetrieveResponse::refusal(&id, RefusalReason::NotConfigured)
            }
            Err(e) => {
                tracing::warn!(error = %e, "relay: grant refused");
                return AlignerRetrieveResponse::refusal(&id, RefusalReason::GrantRejected);
            }
        };
        record.grant_id = Some(claims.jti.clone());
        record.level = Some(claims.lvl);
        let ctx = RetrievalContext {
            request_id: id.clone(),
            level: claims.lvl,
            grant_id: claims.jti.clone(),
            session_id: claims.sid.clone(),
            cancel,
        };
        match self.pool.run(self.handler.clone(), retrieve.payload, ctx).await {
            Ok(found) => {
                let shaped = shape(found, claims.lvl);
                let response = AlignerRetrieveResponse {
                    v: V2,
                    kind: Tag::default(),
                    request_id: id.clone(),
                    ok: true,
                    results: shaped.results,
                    source_names: shaped.source_names,
                    error: None,
                    match_state: shaped.match_state,
                };
                // What pydantic would refuse while building the answer is a node_error.
                if response.check().is_err() {
                    tracing::error!("relay: retrieve produced an answer the contract refuses");
                    return AlignerRetrieveResponse::refusal(&id, RefusalReason::NodeError);
                }
                response
            }
            Err(PoolError::Busy) => {
                tracing::warn!("relay: retrieve refused: every worker is busy and the queue is full");
                AlignerRetrieveResponse::refusal(&id, RefusalReason::Busy)
            }
            Err(PoolError::Timeout) => {
                tracing::warn!("relay: retrieve abandoned: it ran past its time limit");
                AlignerRetrieveResponse::refusal(&id, RefusalReason::NodeError)
            }
            Err(PoolError::Failed(_)) => {
                tracing::error!("relay: retrieve failed");
                AlignerRetrieveResponse::refusal(&id, RefusalReason::NodeError)
            }
        }
    }
}

#[cfg(test)]
mod tests;
