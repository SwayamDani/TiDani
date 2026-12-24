//! Request and response types of the retrieval contract.

use crate::floor::{Features, FloorModel};
use crate::fusion::ExactKind;
use serde::{Deserialize, Serialize};

/// Largest `k` (the contract's `MAX_TOP_K`).
pub const MAX_K: usize = 50;
/// Longest question, in bytes (the contract's `MAX_QUERY_CHARS` is 1,000
/// characters; 4 bytes each at most).
pub const MAX_QUESTION_BYTES: usize = 4_000;
/// Most text one result may carry (the contract's `MAX_CHUNK_CHARS` is
/// 20,000 characters; bytes are the stricter unit).
pub const MAX_RESULT_BYTES: usize = 20_000;

/// A retrieval vertical (§8). Only text and code are served by this crate;
/// tabular has its own path (§8.2) and is reported as unsupported.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Vertical {
    /// Prose and documents.
    Text,
    /// Source code (by file class).
    Code,
    /// Spreadsheets and tables (not served here).
    Tabular,
}

/// Which lanes rank (the floor always uses every lane that ran).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum QueryType {
    /// Keyword and dense fused, exact matches first.
    #[default]
    Auto,
    /// Keyword lane and exact lane only; the question is not embedded
    /// (the contract's `query_type: keyword`; `word*` is a prefix term).
    Keyword,
    /// Dense lane only (the keyword lane still runs, for the floor).
    Semantic,
}

/// Byte caps on what a response carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Caps {
    /// Largest main passage per result (passage selection's `max_bytes`).
    pub passage_bytes: usize,
    /// Most text per result: passages beyond it are dropped, lowest scoring
    /// first; a whole chunk beyond it is cut at a character boundary.
    pub result_bytes: usize,
    /// Most text in the whole response; results that would exceed it are
    /// not added (`truncated.bytes`).
    pub total_bytes: usize,
    /// Return each result's whole chunk instead of its best passage (§7).
    pub whole_chunk: bool,
}

impl Default for Caps {
    fn default() -> Self {
        Caps { passage_bytes: 600, result_bytes: 4_000, total_bytes: 32_000, whole_chunk: false }
    }
}

/// One retrieval.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Request {
    /// The question as the asker typed it (quotes mark phrases).
    pub question: String,
    /// The caller's clearance as the index's integer level; nothing above it
    /// is read, ranked, counted or returned. Comes from the verified grant,
    /// never from the request body.
    pub max_level: i64,
    /// Verticals to answer for; one list each in the response.
    pub verticals: Vec<Vertical>,
    /// Which lanes rank.
    pub query_type: QueryType,
    /// Results per vertical, 1 to [`MAX_K`].
    pub k: usize,
    /// Byte caps.
    pub caps: Caps,
    /// Time budget for the whole request, in milliseconds.
    pub budget_ms: u64,
}

impl Request {
    /// A request with the defaults: text and code, auto, k = 5, default
    /// caps, 2 s.
    pub fn new(question: impl Into<String>, max_level: i64) -> Request {
        Request {
            question: question.into(),
            max_level,
            verticals: vec![Vertical::Text, Vertical::Code],
            query_type: QueryType::Auto,
            k: 5,
            caps: Caps::default(),
            budget_ms: 2_000,
        }
    }
}

/// A lane of the retriever.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Lane {
    /// BM25 over the keyword index.
    Keyword,
    /// The question's vector against the sign-bit codes.
    Dense,
    /// Identifier-like terms and quoted phrases.
    Exact,
}

/// What happened to a lane.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case", tag = "state")]
pub enum LaneState {
    /// Finished within the deadline.
    Ok {
        /// Lane wall time.
        ms: u64,
        /// Hits it contributed.
        candidates: usize,
    },
    /// Not run: not asked for by the query type, nothing to look for, or no
    /// embedder.
    Skipped {
        /// `query_type`, `no_embedder` or `no_identifiers_or_phrases`.
        reason: &'static str,
    },
    /// Did not finish by the lane deadline; its results are discarded.
    TimedOut,
    /// Failed; the request continued without it.
    Failed {
        /// The error, for the local log (never sent in a probe).
        error: String,
    },
}

/// A lane and its state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LaneReport {
    /// Which lane.
    pub lane: Lane,
    /// What happened to it.
    #[serde(flatten)]
    pub state: LaneState,
}

/// Per-vertical outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    /// Results follow.
    Ok,
    /// Nothing cleared the relevance floor, or nothing that did could be
    /// verified (see `dropped`). An explicit empty answer (§7 `no_match`).
    NoMatch,
    /// This crate does not serve the vertical (tabular).
    Unsupported,
    /// No lane produced candidates in time (all failed or timed out), or the
    /// deadline passed before any result was read. Not a refusal: retry or
    /// treat as unknown.
    Incomplete,
}

/// Which lanes support a result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Provenance {
    /// Keyword lane only.
    Lexical,
    /// Dense lane only.
    Dense,
    /// Both lanes.
    Both,
    /// Only the exact lane found it.
    Exact,
}

/// The raw signals behind a result.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Signals {
    /// Rank and BM25 score in the keyword lane.
    pub keyword_rank: Option<u32>,
    /// BM25 (unnormalised, tf = 1).
    pub bm25: Option<f64>,
    /// Rank and cosine (query against the sign-bit code) in the dense lane.
    pub dense_rank: Option<u32>,
    /// Cosine against the sign vector.
    pub cosine: Option<f64>,
    /// How the exact lane matched it, if it did.
    pub exact: Option<ExactKind>,
    /// Fusion score (only comparable within one response).
    pub fused: f64,
    /// The floor's inputs.
    pub features: Features,
}

/// One returned passage. Offsets are bytes: `start`/`end` in the chunk,
/// `file_start`/`file_end` in the file's text (the file itself for plain
/// UTF-8 files, the stored converted text otherwise).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PassageText {
    /// Start byte in the chunk.
    pub start: usize,
    /// End byte in the chunk (exclusive).
    pub end: usize,
    /// Start byte in the file's text.
    pub file_start: usize,
    /// End byte in the file's text (exclusive).
    pub file_end: usize,
    /// The verified text of `start..end`.
    pub text: String,
}

/// How a result's passages were chosen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PassageMode {
    /// Keyword-only selection (no model, or no time for one).
    Keyword,
    /// Keyword windows rescored with the embedder.
    Dense,
    /// The whole chunk (asked for, or small enough).
    Whole,
}

/// One result.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Hit {
    /// The chunk (local id; the relay layer decides what leaves the node).
    pub chunk_id: i64,
    /// Path relative to the source root.
    pub file: String,
    /// Structural unit (`ingest::document::UnitKind` as `u8`).
    pub unit_kind: u8,
    /// Page, slide, sheet, symbol or heading path.
    pub unit_ref: Option<String>,
    /// The chunk's clearance level (at or below the request's).
    pub level: i64,
    /// The one score (§7): calibrated probability of relevance in [0, 1].
    pub score: f32,
    /// A match on its own: `score` at or above the floor, an exact match,
    /// or a dense cosine at or above the calibration's `dense_match`. In a
    /// `weak` response every hit has `false`.
    pub above_floor: bool,
    /// Which lanes found it.
    pub provenance: Provenance,
    /// Raw signals and floor features.
    pub signals: Signals,
    /// How the passages were chosen.
    pub passage_mode: PassageMode,
    /// Passages in chunk order, disjoint; every question term present in the
    /// chunk is in them (unless cut by `caps.result_bytes`).
    pub passages: Vec<PassageText>,
    /// A passage was dropped or cut to meet `caps.result_bytes`.
    pub cut: bool,
}

/// One vertical's results.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct VerticalList {
    /// Which vertical.
    pub vertical: Vertical,
    /// Its outcome.
    pub status: Status,
    /// Best first, at most `k`.
    pub results: Vec<Hit>,
}

/// Candidates that were not served because their text could not be
/// verified (§3.4). `stale_files` are the files to queue for
/// re-examination; they are local ids and never leave the node.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Dropped {
    /// The file changed since it was indexed (or is gone).
    pub stale: usize,
    /// The chunk no longer exists (deleted between ranking and reading).
    pub not_found: usize,
    /// Files whose chunks were stale, each once.
    #[serde(skip)]
    pub stale_files: Vec<index::FileId>,
}

/// What was cut short.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Truncated {
    /// The deadline passed during the read phase; fewer than `k` results.
    pub deadline: bool,
    /// `caps.total_bytes` stopped further results.
    pub bytes: bool,
}

/// Where one request's wall time went (milliseconds); for profiling.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize)]
pub struct Timings {
    /// Ranking: the lanes (keyword, dense scan, exact), fusion and scoring.
    pub rank_ms: f64,
    /// Embedding the question inside the dense lane (part of `rank_ms`).
    pub query_embed_ms: f64,
    /// The read phase as a whole: chunk reads, verification, passage selection.
    pub read_ms: f64,
    /// Time in dense passage selection (embedding the candidate passages).
    pub dense_select_ms: f64,
    /// Results whose passages were chosen densely.
    pub dense_selects: usize,
    /// Passages embedded in total.
    pub passages_embedded: usize,
    /// Time in keyword passage selection (the fallback).
    pub keyword_select_ms: f64,
}

/// The response to a [`Request`].
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Response {
    /// One list per requested vertical, in request order.
    pub lists: Vec<VerticalList>,
    /// The question's confidence: the best candidate's probability.
    pub confidence: f32,
    /// The floor it was compared with, and which model produced both.
    pub floor: f32,
    /// The weight set behind `confidence` and every `score`.
    pub floor_model: FloorModel,
    /// The three-state decision: `match` (some result is a match; each
    /// result says whether it is one in `above_floor`), `weak` (results are
    /// returned, none a match, for the reranker to judge) or `no_match` (no
    /// results; nothing here is on the question's topic).
    pub state: crate::floor::MatchState,
    /// Every lane and what happened to it.
    pub lanes: Vec<LaneReport>,
    /// Candidates not served because they failed verification.
    pub dropped: Dropped,
    /// What was cut short.
    pub truncated: Truncated,
    /// Wall time of the request.
    pub elapsed_ms: u64,
    /// Where the time went.
    pub timings: Timings,
}

impl Response {
    /// The list for `v`, if it was requested.
    pub fn list(&self, v: Vertical) -> Option<&VerticalList> {
        self.lists.iter().find(|l| l.vertical == v)
    }

    /// Every result, in list order.
    pub fn hits(&self) -> impl Iterator<Item = &Hit> {
        self.lists.iter().flat_map(|l| l.results.iter())
    }
}

/// A probe (§7, RFC 0001 §10 routing probe): ranking only, no reads.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProbeRequest {
    /// The question.
    pub question: String,
    /// The caller's level, from the verified grant.
    pub max_level: i64,
    /// Verticals to consider (tabular is ignored).
    pub verticals: Vec<Vertical>,
    /// Time budget in milliseconds; lanes still running then are dropped.
    pub budget_ms: u64,
}

impl ProbeRequest {
    /// Text and code, 250 ms.
    pub fn new(question: impl Into<String>, max_level: i64) -> ProbeRequest {
        ProbeRequest {
            question: question.into(),
            max_level,
            verticals: vec![Vertical::Text, Vertical::Code],
            budget_ms: 250,
        }
    }
}

/// Outcome of a probe.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProbeStatus {
    /// Some candidate is a match (at or above the floor, exact, or strong
    /// dense evidence).
    Match,
    /// Nothing is a match, but something here is on the question's topic.
    Weak,
    /// Nothing here is on the question's topic.
    NoMatch,
    /// No lane produced candidates in time.
    Unavailable,
}

/// A lane's state as a probe reports it: no counts, no messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProbeLane {
    /// Finished in time.
    Ok,
    /// Not run.
    Skipped,
    /// Dropped at the deadline.
    TimedOut,
    /// Failed.
    Failed,
}

/// The probe response. Everything in it is a number or an enum derived from
/// scores: no text, no ids, no names, no paths (RFC 0001 §10.2 tier 1).
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct ProbeResponse {
    /// Match, no match, or unavailable.
    pub status: ProbeStatus,
    /// Best candidate's calibrated probability, rounded to 0.01.
    pub confidence: f32,
    /// The floor it was compared with.
    pub floor: f32,
    /// Which weight set scored it.
    pub floor_model: FloorModel,
    /// Candidates at or above the floor, capped at [`PROBE_COUNT_CAP`].
    pub above_floor: u32,
    /// The best candidate is in the top 10 of both keyword and dense lanes.
    pub lanes_agree: bool,
    /// The best candidate was an exact (identifier or phrase) match.
    pub exact_match: bool,
    /// Keyword lane state.
    pub keyword: ProbeLane,
    /// Dense lane state.
    pub dense: ProbeLane,
    /// Exact lane state.
    pub exact: ProbeLane,
    /// Wall time of the probe.
    pub elapsed_ms: u64,
}

/// Cap on [`ProbeResponse::above_floor`]: a larger count would say how much
/// a node holds on a topic, not how well it can answer.
pub const PROBE_COUNT_CAP: u32 = 20;
