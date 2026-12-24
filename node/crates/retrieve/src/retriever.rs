//! The retriever: lanes, fusion, floor, verified reads, passages.

use crate::embedder::QueryEmbedder;
use crate::error::{Error, Result};
use crate::floor::{Calibration, Features, FloorModel, MatchState, TopicFeatures};
use crate::fusion::{fuse, Candidate, ExactPolicy, Fusion, LaneHit};
use crate::lanes::{self, LaneInputs, LaneResults};
use crate::query;
use crate::types::*;
use index::{FsSource, Index, ReadOutcome, SourceReader};
use ingest::passage::{self, PassageOptions, Selection, DENSE_CANDIDATES};
use ingest::FileClass;
use serde::Serialize;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Candidate depths: how many hits each lane contributes to fusion.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Depths {
    /// Keyword lane (BM25 top-N).
    pub keyword: usize,
    /// Dense lane (sign-bit scan top-N); also the sample the floor's
    /// `dense_z` is standardised against.
    pub dense: usize,
    /// Most chunks an identifier or phrase may match and still count as
    /// exact (selectivity cap).
    pub exact: usize,
    /// Phrase candidates (chunks with every word) read and verified.
    pub phrase_candidates: usize,
    /// "Both lanes agree" means rank at most this in each.
    pub agree: u32,
}

impl Default for Depths {
    fn default() -> Self {
        Depths { keyword: 100, dense: 100, exact: 50, phrase_candidates: 200, agree: 10 }
    }
}

/// Retriever settings. The defaults are the measured choices (README).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Config {
    /// Candidate depths.
    pub depths: Depths,
    /// Fusion method.
    pub fusion: Fusion,
    /// The relevance floor.
    pub calibration: Calibration,
    /// Where exact-lane matches go in the fused order (`Off` also skips the
    /// exact lane).
    pub exact: ExactPolicy,
    /// Share of the request budget the lanes may use; the rest is for
    /// reading and passage selection.
    pub lane_share: f64,
    /// Use dense passage selection when the budget allows it.
    pub dense_passages: bool,
    /// Dense passage selection runs for the best this many results of a
    /// request (in the order they are read); the rest use keyword
    /// selection. Each dense selection embeds several passages, so on a
    /// request for many results unbounded dense selection takes seconds
    /// (SWA-21). `usize::MAX` means every result.
    pub dense_passage_results: usize,
    /// Most results one file may take in one vertical list on the first
    /// pass over the ranking; 0 means no cap. Skipped candidates are kept
    /// and backfill a list that is still short of `k` (a priority, not an
    /// exclusion).
    pub max_per_file: usize,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            depths: Depths::default(),
            fusion: DEFAULT_FUSION,
            calibration: Calibration::shipped(),
            exact: ExactPolicy::Lift,
            lane_share: 0.6,
            dense_passages: true,
            dense_passage_results: DEFAULT_DENSE_PASSAGE_RESULTS,
            max_per_file: 2,
        }
    }
}

/// Results per request that get dense passage selection (see
/// [`Config::dense_passage_results`]).
pub const DEFAULT_DENSE_PASSAGE_RESULTS: usize = 3;

/// The default fusion (README, "Fusion": the best of RRF and six weights
/// on the SciFact train split).
pub const DEFAULT_FUSION: Fusion = Fusion::Weighted { keyword: 0.4 };

/// A scored candidate.
#[derive(Debug, Clone, PartialEq)]
pub struct Scored {
    /// The fused candidate.
    pub candidate: Candidate,
    /// Its floor features.
    pub features: Features,
    /// Calibrated probability of relevance.
    pub p: f32,
    /// A match on its own: `p` at or above the floor, an exact match, or a
    /// dense cosine at or above the calibration's `dense_match` (full model).
    pub strong: bool,
}

/// The ranking phase's output: fused, scored candidates, before any read.
#[derive(Debug, Clone, PartialEq)]
pub struct Ranked {
    /// In fused order (exact tier first).
    pub candidates: Vec<Scored>,
    /// Best candidate's probability (0 when there are none).
    pub confidence: f32,
    /// The floor for `confidence`.
    pub floor: f32,
    /// The weight set used.
    pub floor_model: FloorModel,
    /// The three-state decision (README, "Relevance floor").
    pub state: MatchState,
    /// The question-level features behind a `no_match`.
    pub topic: TopicFeatures,
    /// Their score, and the threshold below which the answer is `no_match`.
    pub topic_score: f32,
    /// See `topic_score`.
    pub topic_floor: f32,
    /// What happened to each lane.
    pub lanes: Vec<LaneReport>,
    /// Some lane that ranks (or the exact lane) produced a result set.
    pub ranked_any: bool,
    dense_query: Option<Vec<f32>>,
    embed_ms: f64,
}

/// The retriever over one index.
pub struct Retriever {
    index: Index,
    embedder: Option<Arc<dyn QueryEmbedder>>,
    source: Arc<dyn SourceReader + Send + Sync>,
    config: Config,
}

fn vertical_of(rel_path: &str) -> Vertical {
    match FileClass::from_path(Path::new(rel_path)) {
        FileClass::Code => Vertical::Code,
        _ => Vertical::Text,
    }
}

fn cut_at_char(s: &str, max: usize) -> usize {
    if s.len() <= max {
        return s.len();
    }
    let mut i = max;
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// Absent from a lane: if the lane returned fewer than its depth, it listed
/// every visible text with a score, so the true score is 0 (keyword) or the
/// candidate was below its last hit; otherwise it is at most the lane's last
/// score, which is used as the estimate.
fn absent_score(hits: &[LaneHit], depth: usize, exhausted_value: f64) -> f64 {
    if hits.len() < depth {
        exhausted_value
    } else {
        hits.last().map_or(exhausted_value, |h| h.score)
    }
}

impl Retriever {
    /// A retriever reading plain files from the local file system.
    pub fn new(index: Index, embedder: Option<Arc<dyn QueryEmbedder>>, config: Config) -> Self {
        Retriever { index, embedder, source: Arc::new(FsSource), config }
    }

    /// Reads file contents through `source` instead (tests, sandboxes).
    pub fn with_source(mut self, source: Arc<dyn SourceReader + Send + Sync>) -> Self {
        self.source = source;
        self
    }

    /// The settings.
    pub fn config(&self) -> &Config {
        &self.config
    }

    /// The index searched.
    pub fn index(&self) -> &Index {
        &self.index
    }

    /// Runs the lanes, fuses and scores, without reading any chunk text
    /// (except phrase verification when `verify_phrases`). Public for the
    /// measurement binary; [`Retriever::retrieve`] and [`Retriever::probe`]
    /// are the contract.
    pub fn rank(
        &self,
        question: &str,
        max_level: i64,
        query_type: QueryType,
        lane_deadline: Instant,
        verify_phrases: bool,
    ) -> Ranked {
        let parsed = query::parse(question);
        let (run_kw, run_dense, run_exact, rank_kw, rank_dense) = match query_type {
            QueryType::Auto => (true, true, self.config.exact != ExactPolicy::Off, true, true),
            QueryType::Keyword => (true, false, self.config.exact != ExactPolicy::Off, true, false),
            QueryType::Semantic => (true, true, false, false, true),
        };
        let d = self.config.depths;
        let res: LaneResults = lanes::run(
            &self.index,
            self.embedder.as_ref(),
            &self.source,
            LaneInputs { parsed, max_level, depths: d, run_keyword: run_kw, run_dense, run_exact, verify_phrases },
            lane_deadline,
        );
        let empty = Vec::new();
        let kw_hits = res.keyword.as_ref().map_or(&empty, |k| &k.hits);
        let de_hits = res.dense.as_ref().map_or(&empty, |k| &k.hits);
        let exact = res.exact.as_ref().map(|x| x.matches.clone()).unwrap_or_default();
        let cands = fuse(kw_hits, de_hits, &exact, self.config.fusion, rank_kw, rank_dense, self.config.exact);
        let ranked_any =
            (rank_kw && res.keyword.is_some()) || (rank_dense && res.dense.is_some()) || res.exact.is_some();

        let dense_model = match (&res.dense, &self.embedder) {
            (Some(_), Some(e)) => Some(e.identity()),
            _ => None,
        };
        let cal = &self.config.calibration;
        let (floor_model, weights, floor) = cal.select(dense_model.as_deref());
        let weights = *weights;

        let idf_mass = res.keyword.as_ref().map_or(0.0, |k| k.idf_mass);
        let coverage = res.keyword.as_ref().map_or(0.0, |k| k.coverage);
        let kw_absent = absent_score(kw_hits, d.keyword, 0.0);
        let (de_mean, de_sd) = res.dense.as_ref().map_or((0.0, 0.0), |x| (x.mean, x.sd));
        let de_absent = absent_score(de_hits, d.dense, de_hits.last().map_or(0.0, |h| h.score));
        let z = |cos: f64| {
            if de_sd > 1e-9 {
                ((cos - de_mean) / de_sd) as f32
            } else {
                0.0
            }
        };
        let mut confidence = 0f32;
        let candidates: Vec<Scored> = cands
            .into_iter()
            .map(|c| {
                let bm25 = c.keyword.map_or(kw_absent, |k| k.1);
                let mut f = Features {
                    keyword: if idf_mass > 0.0 { (bm25 / idf_mass) as f32 } else { 0.0 },
                    coverage,
                    exact: if c.exact.is_some() { 1.0 } else { 0.0 },
                    ..Default::default()
                };
                if res.dense.is_some() {
                    let cos = c.dense.map_or(de_absent, |x| x.1);
                    f.dense_cos = cos as f32;
                    f.dense_z = z(cos);
                    let both = matches!((c.keyword, c.dense), (Some(k), Some(x)) if k.0 <= d.agree && x.0 <= d.agree);
                    f.both = if both { 1.0 } else { 0.0 };
                }
                let mut p = weights.probability(&f);
                // An identifier or phrase the asker typed, found verbatim in
                // a chunk they may read, is a match by definition (README).
                if c.exact.is_some() {
                    p = p.max(floor);
                }
                confidence = confidence.max(p);
                let dense_strong =
                    floor_model == FloorModel::Full && c.dense.is_some_and(|x| x.1 as f32 >= cal.dense_match);
                Scored { candidate: c, features: f, p, strong: p >= floor || dense_strong }
            })
            .collect();
        let topic = TopicFeatures {
            confidence_logit: TopicFeatures::logit(confidence),
            dense_cos: de_hits.first().map_or(0.0, |h| h.score as f32),
            keyword: candidates.iter().map(|s| s.features.keyword).fold(0.0, f32::max),
            coverage,
            names_absent: res.keyword.as_ref().map_or(0.0, |k| k.names_absent),
        };
        let any_strong = candidates.iter().any(|s| s.strong);
        let state = cal.state(floor_model, any_strong, &topic);
        let t = cal.topic(floor_model);
        Ranked {
            candidates,
            confidence,
            floor,
            floor_model,
            state,
            topic,
            topic_score: t.score(&topic),
            topic_floor: t.no_match_below,
            lanes: res.reports,
            ranked_any,
            dense_query: res.dense.as_ref().map(|x| x.query.clone()),
            embed_ms: res.dense.as_ref().map_or(0.0, |x| x.embed_ms),
        }
    }

    fn validate(question: &str, verticals: &[Vertical], budget_ms: u64) -> Result<()> {
        if question.trim().is_empty() {
            return Err(Error::Invalid("empty question".into()));
        }
        if question.len() > MAX_QUESTION_BYTES {
            return Err(Error::Invalid(format!("question of {} bytes, at most {MAX_QUESTION_BYTES}", question.len())));
        }
        if verticals.is_empty() {
            return Err(Error::Invalid("no verticals".into()));
        }
        if budget_ms == 0 {
            return Err(Error::Invalid("zero time budget".into()));
        }
        Ok(())
    }

    /// Requested verticals in request order, each once.
    fn verticals(req: &[Vertical]) -> Vec<Vertical> {
        let mut v = Vec::new();
        for &x in req {
            if !v.contains(&x) {
                v.push(x);
            }
        }
        v
    }

    /// One retrieval (§7).
    pub fn retrieve(&self, req: &Request) -> Result<Response> {
        Self::validate(&req.question, &req.verticals, req.budget_ms)?;
        if req.k == 0 || req.k > MAX_K {
            return Err(Error::Invalid(format!("k = {}, must be 1..={MAX_K}", req.k)));
        }
        let start = Instant::now();
        let budget = Duration::from_millis(req.budget_ms);
        let deadline = start + budget;
        let lane_deadline = start + budget.mul_f64(self.config.lane_share.clamp(0.05, 1.0));
        let verticals = Self::verticals(&req.verticals);
        let served: Vec<Vertical> = verticals.iter().copied().filter(|v| *v != Vertical::Tabular).collect();
        let mut lists: Vec<VerticalList> = verticals
            .iter()
            .map(|&v| VerticalList {
                vertical: v,
                status: if v == Vertical::Tabular { Status::Unsupported } else { Status::NoMatch },
                results: Vec::new(),
            })
            .collect();
        let mut resp = Response {
            lists: Vec::new(),
            confidence: 0.0,
            floor: self.config.calibration.floor_keyword_only,
            floor_model: FloorModel::KeywordOnly,
            state: MatchState::NoMatch,
            lanes: Vec::new(),
            dropped: Dropped::default(),
            truncated: Truncated::default(),
            elapsed_ms: 0,
            timings: Timings::default(),
        };
        if served.is_empty() {
            resp.lists = lists;
            resp.elapsed_ms = start.elapsed().as_millis() as u64;
            return Ok(resp);
        }

        let ranked = self.rank(&req.question, req.max_level, req.query_type, lane_deadline, true);
        resp.timings.rank_ms = start.elapsed().as_secs_f64() * 1e3;
        resp.timings.query_embed_ms = ranked.embed_ms;
        resp.confidence = ranked.confidence;
        resp.state = if ranked.ranked_any { ranked.state } else { MatchState::NoMatch };
        resp.floor = ranked.floor;
        resp.floor_model = ranked.floor_model;
        resp.lanes = ranked.lanes.clone();

        let set = |lists: &mut Vec<VerticalList>, s: Status| {
            for l in lists.iter_mut().filter(|l| l.vertical != Vertical::Tabular) {
                l.status = s;
            }
        };
        if !ranked.ranked_any {
            set(&mut lists, Status::Incomplete);
        } else if ranked.state != MatchState::NoMatch && !ranked.candidates.is_empty() {
            let t = Instant::now();
            self.read_phase(req, &ranked, &mut lists, &mut resp, deadline)?;
            resp.timings.read_ms = t.elapsed().as_secs_f64() * 1e3;
        }
        resp.lists = lists;
        resp.elapsed_ms = start.elapsed().as_millis() as u64;
        Ok(resp)
    }

    fn read_phase(
        &self,
        req: &Request,
        ranked: &Ranked,
        lists: &mut [VerticalList],
        resp: &mut Response,
        deadline: Instant,
    ) -> Result<()> {
        let reader = self.index.reader()?;
        let mut total = 0usize;
        let mut dense_cost_ms: Option<f64> = None;
        let mut dense_done = 0usize;
        // Pass 0 walks the ranking and skips a candidate whose file already
        // has `max_per_file` results in its list (before any read); pass 1
        // walks the skipped ones, in fused order, to fill lists still short
        // of `k`.
        let cap = self.config.max_per_file;
        let mut per_file: std::collections::HashMap<(usize, i64), usize> = std::collections::HashMap::new();
        let mut deferred: Vec<&Scored> = Vec::new();
        'passes: for pass in 0..2 {
            let walk: Vec<&Scored> =
                if pass == 0 { ranked.candidates.iter().collect() } else { std::mem::take(&mut deferred) };
            for s in walk {
                let open = lists.iter().any(|l| l.vertical != Vertical::Tabular && l.results.len() < req.k);
                if !open {
                    break 'passes;
                }
                if Instant::now() >= deadline {
                    resp.truncated.deadline = true;
                    break 'passes;
                }
                let c = &s.candidate;
                let Some(loc) = reader.chunk_location(c.chunk_id, req.max_level)? else {
                    resp.dropped.not_found += 1;
                    continue;
                };
                let v = vertical_of(&loc.rel_path);
                let Some(li) = lists.iter().position(|l| l.vertical == v && l.results.len() < req.k) else {
                    continue;
                };
                if pass == 0 && cap > 0 && per_file.get(&(li, loc.file_id)).copied().unwrap_or(0) >= cap {
                    deferred.push(s);
                    continue;
                }
                let text = match reader.read_chunk(c.chunk_id, req.max_level, &*self.source)? {
                    ReadOutcome::Text(t) => t,
                    ReadOutcome::Stale { file_id } => {
                        resp.dropped.stale += 1;
                        if !resp.dropped.stale_files.contains(&file_id) {
                            resp.dropped.stale_files.push(file_id);
                        }
                        continue;
                    }
                    ReadOutcome::NotFound => {
                        resp.dropped.not_found += 1;
                        continue;
                    }
                };
                let caps = req.caps;
                let result_cap = caps.result_bytes.min(MAX_RESULT_BYTES);
                let (sel, mode) = if caps.whole_chunk {
                    (
                        Selection {
                            passages: vec![passage::Passage { start: 0, end: text.len(), score: 0.0 }],
                            whole: true,
                        },
                        PassageMode::Whole,
                    )
                } else {
                    let opts = PassageOptions { max_bytes: caps.passage_bytes.max(1), code: v == Vertical::Code };
                    let left_ms = deadline.saturating_duration_since(Instant::now()).as_secs_f64() * 1e3;
                    // Embedding a passage costs several query embeddings (longer
                    // input); until one dense selection has been timed, assume 4x.
                    let est = dense_cost_ms.unwrap_or(ranked.embed_ms * DENSE_CANDIDATES as f64 * 4.0);
                    let dense = match (&self.embedder, &ranked.dense_query) {
                        (Some(e), Some(q))
                            if self.config.dense_passages
                                && dense_done < self.config.dense_passage_results
                                && left_ms > est =>
                        {
                            let t = Instant::now();
                            let r = passage::select_dense(&text, &req.question, &opts, q, |xs| {
                                resp.timings.passages_embedded += xs.len();
                                e.embed_passages(xs).map_err(ingest::Error::Counter)
                            });
                            let ms = t.elapsed().as_secs_f64() * 1e3;
                            dense_cost_ms = Some(ms);
                            resp.timings.dense_select_ms += ms;
                            dense_done += 1;
                            if r.is_ok() {
                                resp.timings.dense_selects += 1;
                            }
                            r.ok()
                        }
                        _ => None,
                    };
                    match dense {
                        Some(sel) => {
                            let m = if sel.whole { PassageMode::Whole } else { PassageMode::Dense };
                            (sel, m)
                        }
                        None => {
                            let t = Instant::now();
                            let sel = passage::select(&text, &req.question, &opts);
                            resp.timings.keyword_select_ms += t.elapsed().as_secs_f64() * 1e3;
                            let m = if sel.whole { PassageMode::Whole } else { PassageMode::Keyword };
                            (sel, m)
                        }
                    }
                };
                // Result cap: keep the best-scoring passages that fit.
                let mut ps = sel.passages.clone();
                let mut cut = false;
                if sel.bytes() > result_cap {
                    cut = true;
                    let mut order: Vec<usize> = (0..ps.len()).collect();
                    order.sort_by(|&a, &b| ps[b].score.total_cmp(&ps[a].score).then(a.cmp(&b)));
                    let mut keep = vec![false; ps.len()];
                    let mut used = 0;
                    for i in order {
                        let len = ps[i].end - ps[i].start;
                        if used + len <= result_cap {
                            keep[i] = true;
                            used += len;
                        } else if used == 0 {
                            let e = ps[i].start + cut_at_char(&text[ps[i].start..ps[i].end], result_cap);
                            ps[i].end = e;
                            keep[i] = e > ps[i].start;
                            used += e - ps[i].start;
                        }
                    }
                    let mut k = keep.into_iter();
                    ps.retain(|_| k.next().unwrap_or(false));
                }
                let bytes: usize = ps.iter().map(|p| p.end - p.start).sum();
                if total + bytes > caps.total_bytes {
                    resp.truncated.bytes = true;
                    break 'passes;
                }
                total += bytes;
                let passages = ps
                    .iter()
                    .map(|p| PassageText {
                        start: p.start,
                        end: p.end,
                        file_start: loc.start + p.start,
                        file_end: loc.start + p.end,
                        text: text[p.start..p.end].to_string(),
                    })
                    .collect();
                let provenance = match (c.keyword.is_some(), c.dense.is_some()) {
                    (true, true) => Provenance::Both,
                    (true, false) => Provenance::Lexical,
                    (false, true) => Provenance::Dense,
                    (false, false) => Provenance::Exact,
                };
                *per_file.entry((li, loc.file_id)).or_insert(0) += 1;
                lists[li].results.push(Hit {
                    chunk_id: c.chunk_id,
                    file: loc.rel_path.clone(),
                    unit_kind: loc.unit_kind,
                    unit_ref: loc.unit_ref.clone(),
                    level: loc.level,
                    score: s.p,
                    above_floor: s.strong,
                    provenance,
                    signals: Signals {
                        keyword_rank: c.keyword.map(|k| k.0),
                        bm25: c.keyword.map(|k| k.1),
                        dense_rank: c.dense.map(|x| x.0),
                        cosine: c.dense.map(|x| x.1),
                        exact: c.exact,
                        fused: c.fused,
                        features: s.features,
                    },
                    passage_mode: mode,
                    passages,
                    cut,
                });
            }
        }
        for l in lists.iter_mut().filter(|l| l.vertical != Vertical::Tabular) {
            l.status = if !l.results.is_empty() {
                Status::Ok
            } else if resp.truncated.deadline {
                Status::Incomplete
            } else {
                Status::NoMatch
            };
        }
        Ok(())
    }

    /// A probe (§7, RFC 0001 §10): ranks without reading any chunk text and
    /// returns only a confidence summary.
    pub fn probe(&self, req: &ProbeRequest) -> Result<ProbeResponse> {
        Self::validate(&req.question, &req.verticals, req.budget_ms)?;
        let start = Instant::now();
        let deadline = start + Duration::from_millis(req.budget_ms);
        let verticals = Self::verticals(&req.verticals);
        let want_text = verticals.contains(&Vertical::Text);
        let want_code = verticals.contains(&Vertical::Code);
        let lane = |reports: &[LaneReport], l: Lane| {
            reports.iter().find(|r| r.lane == l).map_or(ProbeLane::Skipped, |r| match r.state {
                LaneState::Ok { .. } => ProbeLane::Ok,
                LaneState::Skipped { .. } => ProbeLane::Skipped,
                LaneState::TimedOut => ProbeLane::TimedOut,
                LaneState::Failed { .. } => ProbeLane::Failed,
            })
        };
        if !want_text && !want_code {
            return Ok(ProbeResponse {
                status: ProbeStatus::Unavailable,
                confidence: 0.0,
                floor: self.config.calibration.floor_keyword_only,
                floor_model: FloorModel::KeywordOnly,
                above_floor: 0,
                lanes_agree: false,
                exact_match: false,
                keyword: ProbeLane::Skipped,
                dense: ProbeLane::Skipped,
                exact: ProbeLane::Skipped,
                elapsed_ms: start.elapsed().as_millis() as u64,
            });
        }
        let ranked = self.rank(&req.question, req.max_level, QueryType::Auto, deadline, false);
        let mut kept: Vec<&Scored> = Vec::new();
        if want_text && want_code {
            kept.extend(ranked.candidates.iter());
        } else {
            let reader = self.index.reader()?;
            for s in &ranked.candidates {
                if Instant::now() >= deadline {
                    break;
                }
                if let Some(loc) = reader.chunk_location(s.candidate.chunk_id, req.max_level)? {
                    let v = vertical_of(&loc.rel_path);
                    if (v == Vertical::Text && want_text) || (v == Vertical::Code && want_code) {
                        kept.push(s);
                    }
                }
            }
        }
        let best = kept.iter().max_by(|a, b| a.p.total_cmp(&b.p).then(b.candidate.text_id.cmp(&a.candidate.text_id)));
        let confidence = best.map_or(0.0, |b| b.p);
        let above = kept.iter().filter(|s| s.strong).count() as u32;
        let status = if !ranked.ranked_any {
            ProbeStatus::Unavailable
        } else if best.is_none() {
            ProbeStatus::NoMatch
        } else if kept.iter().any(|s| s.strong) {
            ProbeStatus::Match
        } else {
            // The topic decision is the question's, over every vertical
            // (no text is read in a probe to restrict it further).
            match ranked.state {
                MatchState::NoMatch => ProbeStatus::NoMatch,
                _ => ProbeStatus::Weak,
            }
        };
        Ok(ProbeResponse {
            status,
            confidence: (confidence * 100.0).round() / 100.0,
            floor: ranked.floor,
            floor_model: ranked.floor_model,
            above_floor: above.min(PROBE_COUNT_CAP),
            lanes_agree: best.is_some_and(|b| b.features.both > 0.0),
            exact_match: best.is_some_and(|b| b.candidate.exact.is_some()),
            keyword: lane(&ranked.lanes, Lane::Keyword),
            dense: lane(&ranked.lanes, Lane::Dense),
            exact: lane(&ranked.lanes, Lane::Exact),
            elapsed_ms: start.elapsed().as_millis() as u64,
        })
    }
}
