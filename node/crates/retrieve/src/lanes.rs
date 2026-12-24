//! The three lanes, each on its own thread, collected under a deadline.
//!
//! A lane that has not reported by the deadline is dropped and reported as
//! timed out. Its thread is not killed (neither SQLite nor ONNX Runtime can
//! be interrupted from here without hooks the index does not expose); it
//! runs to completion against its own `Index` clone and its result is
//! discarded. Lanes are short (a few milliseconds to tens), so this bounds
//! the caller's latency, not the machine's work.

use crate::embedder::QueryEmbedder;
use crate::exact;
use crate::fusion::{ExactKind, LaneHit};
use crate::query::ParsedQuery;
use crate::retriever::Depths;
use crate::types::{Lane, LaneReport, LaneState};
use index::{Index, MatchMode, QueryTerm, SourceReader};
use std::collections::BTreeMap;
use std::sync::mpsc;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Most question terms whose visibility is checked for `coverage`.
pub(crate) const COVERAGE_TERMS: usize = 16;

/// BM25's idf, as the index computes it (`fts5.rs`).
pub(crate) fn idf(n: u64, df: u64) -> f64 {
    let (n, df) = (n as f64, df as f64);
    (1.0 + (n - df + 0.5) / (df + 0.5)).ln()
}

pub(crate) struct KeywordOut {
    pub hits: Vec<LaneHit>,
    /// Sum of idf over the question's distinct terms.
    pub idf_mass: f64,
    /// Share of the rarest terms' idf that is visible at the caller's level.
    pub coverage: f32,
    /// Share of the question's name terms not visible at the caller's level
    /// (0 when it names nothing).
    pub names_absent: f32,
}

pub(crate) struct DenseOut {
    pub hits: Vec<LaneHit>,
    pub query: Vec<f32>,
    /// Mean and standard deviation of the lane's scores.
    pub mean: f64,
    pub sd: f64,
    /// Time to embed the question (the cost estimate for dense passages).
    pub embed_ms: f64,
}

pub(crate) struct ExactOut {
    pub matches: BTreeMap<i64, (i64, ExactKind)>,
}

pub(crate) struct LaneInputs {
    pub parsed: ParsedQuery,
    pub max_level: i64,
    pub depths: Depths,
    pub run_keyword: bool,
    pub run_dense: bool,
    pub run_exact: bool,
    /// Verify phrases against chunk text (false in probe mode: no reads).
    pub verify_phrases: bool,
}

#[derive(Default)]
pub(crate) struct LaneResults {
    pub keyword: Option<KeywordOut>,
    pub dense: Option<DenseOut>,
    pub exact: Option<ExactOut>,
    pub reports: Vec<LaneReport>,
}

enum Msg {
    Keyword(index::Result<KeywordOut>, u64),
    Dense(std::result::Result<DenseOut, String>, u64),
    Exact(index::Result<ExactOut>, u64),
}

fn keyword_lane(idx: &Index, inp: &LaneInputs) -> index::Result<KeywordOut> {
    let r = idx.reader()?;
    let terms = r.query_terms(&inp.parsed.text);
    // Nothing visible at the caller's level: every search below would walk
    // all its postings and return nothing (see `Reader::any_visible`).
    let any_visible = r.any_visible(inp.max_level)?;
    let hits: Vec<LaneHit> = if any_visible {
        r.search_terms(&terms, MatchMode::Any, inp.max_level, inp.depths.keyword)?
            .into_iter()
            .map(LaneHit::from)
            .collect()
    } else {
        Vec::new()
    };
    let (n, _) = r.keyword_collection()?;
    // The floor's normaliser uses the question's content terms (stop words
    // dropped, as passage selection does): on a small node "how" or "did"
    // may be absent, and would otherwise weigh as much as a rare name.
    let mut distinct: Vec<QueryTerm> = Vec::new();
    for (term, _) in ingest::passage::query_terms(&inp.parsed.text) {
        if !distinct.iter().any(|d| d.term == term) {
            distinct.push(QueryTerm { term, prefix: false });
        }
    }
    let mut weighted: Vec<(f64, u64, QueryTerm)> = Vec::with_capacity(distinct.len());
    for t in distinct {
        let df = r.doc_frequency(&t.term)?;
        weighted.push((idf(n, df), df, t));
    }
    let idf_mass: f64 = weighted.iter().map(|w| w.0).sum();
    weighted.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.2.term.cmp(&b.2.term)));
    let mut considered = 0.0;
    let mut visible = 0.0;
    for (w, df, t) in weighted.iter().take(COVERAGE_TERMS) {
        considered += w;
        // Visibility at the caller's level: a term that exists only above
        // it counts as absent (df is global, so it cannot decide this).
        if *df > 0
            && any_visible
            && !r.search_terms(std::slice::from_ref(t), MatchMode::Any, inp.max_level, 1)?.is_empty()
        {
            visible += w;
        }
    }
    let coverage = if considered > 0.0 { (visible / considered) as f32 } else { 0.0 };
    // Names: the terms of capitalised words after the first, each once.
    let mut name_terms: Vec<QueryTerm> = Vec::new();
    for name in names(&inp.parsed.text).into_iter().take(MAX_NAMES) {
        for t in r.query_terms(name) {
            if !name_terms.iter().any(|d| d.term == t.term) {
                name_terms.push(QueryTerm { term: t.term, prefix: false });
            }
        }
    }
    let mut absent = 0usize;
    for t in &name_terms {
        if !any_visible || r.search_terms(std::slice::from_ref(t), MatchMode::Any, inp.max_level, 1)?.is_empty() {
            absent += 1;
        }
    }
    let names_absent = if name_terms.is_empty() { 0.0 } else { absent as f32 / name_terms.len() as f32 };
    Ok(KeywordOut { hits, idf_mass, coverage, names_absent })
}

/// Most names checked per question.
const MAX_NAMES: usize = 16;

/// The question's names: words after the first whose first letter or digit
/// is an upper-case letter, without surrounding punctuation or a possessive
/// `'s`. Used only to ask whether the node has ever seen what the question
/// names (the floor's `names_absent`).
pub(crate) fn names(question: &str) -> Vec<&str> {
    question
        .split_whitespace()
        .skip(1)
        .filter_map(|w| {
            let w = w.trim_matches(|c: char| !c.is_alphanumeric());
            let w = w.strip_suffix("'s").or_else(|| w.strip_suffix("\u{2019}s")).unwrap_or(w);
            w.chars().find(|c| c.is_alphanumeric()).is_some_and(char::is_uppercase).then_some(w)
        })
        .collect()
}

fn dense_lane(idx: &Index, emb: &dyn QueryEmbedder, inp: &LaneInputs) -> std::result::Result<DenseOut, String> {
    let t = Instant::now();
    let query = emb.embed_query(&inp.parsed.text)?;
    let embed_ms = t.elapsed().as_secs_f64() * 1e3;
    let r = idx.reader().map_err(|e| e.to_string())?;
    // With the hot tier the best candidates are re-ranked by the 4-bit codes the queried files have (RFC 0002
    // §3.9); files without codes keep their sign-bit score. Twice the depth, so a promoted text just outside
    // the sign-bit top list can move in.
    let rescore = if idx.has_hot_tier() { inp.depths.dense * 2 } else { 0 };
    let hits: Vec<LaneHit> = r
        .vector_search(&query, inp.max_level, inp.depths.dense, rescore)
        .map_err(|e| e.to_string())?
        .into_iter()
        .map(LaneHit::from)
        .collect();
    let n = hits.len().max(1) as f64;
    let mean = hits.iter().map(|h| h.score).sum::<f64>() / n;
    let sd = (hits.iter().map(|h| (h.score - mean).powi(2)).sum::<f64>() / n).sqrt();
    Ok(DenseOut { hits, query, mean, sd, embed_ms })
}

fn ms(t: Instant) -> u64 {
    t.elapsed().as_millis() as u64
}

/// Runs the lanes `inp` asks for and collects what finishes by `deadline`.
pub(crate) fn run(
    idx: &Index,
    embedder: Option<&Arc<dyn QueryEmbedder>>,
    src: &Arc<dyn SourceReader + Send + Sync>,
    inp: LaneInputs,
    deadline: Instant,
) -> LaneResults {
    let inp = Arc::new(inp);
    let (tx, rx) = mpsc::channel::<Msg>();
    let mut out = LaneResults::default();
    let mut pending: Vec<Lane> = Vec::new();

    let mut spawn = |lane: Lane, f: Box<dyn FnOnce() -> Msg + Send>| {
        let tx = tx.clone();
        let name = format!("retrieve-{lane:?}").to_lowercase();
        match std::thread::Builder::new().name(name).spawn(move || {
            let _ = tx.send(f());
        }) {
            Ok(_) => pending.push(lane),
            Err(e) => out.reports.push(LaneReport { lane, state: LaneState::Failed { error: format!("thread: {e}") } }),
        }
    };

    if inp.run_keyword {
        let (i, p) = (idx.clone(), inp.clone());
        spawn(
            Lane::Keyword,
            Box::new(move || {
                let t = Instant::now();
                let r = keyword_lane(&i, &p);
                Msg::Keyword(r, ms(t))
            }),
        );
    }
    if inp.run_dense {
        if let Some(e) = embedder {
            let (i, p, e) = (idx.clone(), inp.clone(), e.clone());
            spawn(
                Lane::Dense,
                Box::new(move || {
                    let t = Instant::now();
                    let r = dense_lane(&i, &*e, &p);
                    Msg::Dense(r, ms(t))
                }),
            );
        }
    }
    let has_exact = !inp.parsed.identifiers.is_empty() || !inp.parsed.phrases.is_empty();
    if inp.run_exact && has_exact {
        let (i, p, s) = (idx.clone(), inp.clone(), src.clone());
        spawn(
            Lane::Exact,
            Box::new(move || {
                let t = Instant::now();
                let r = exact::exact_lane(&i, &*s, &p);
                Msg::Exact(r, ms(t))
            }),
        );
    }
    drop(tx);

    let mut skipped = Vec::new();
    if !inp.run_keyword {
        skipped.push((Lane::Keyword, "query_type"));
    }
    if !inp.run_dense {
        skipped.push((Lane::Dense, "query_type"));
    } else if embedder.is_none() {
        skipped.push((Lane::Dense, "no_embedder"));
    }
    if !inp.run_exact {
        skipped.push((Lane::Exact, "query_type"));
    } else if !has_exact {
        skipped.push((Lane::Exact, "no_identifiers_or_phrases"));
    }

    while !pending.is_empty() {
        let now = Instant::now();
        let left = deadline.saturating_duration_since(now);
        if left == Duration::ZERO {
            break;
        }
        let msg = match rx.recv_timeout(left) {
            Ok(m) => m,
            Err(_) => break,
        };
        let (lane, state) = match msg {
            Msg::Keyword(r, t) => (
                Lane::Keyword,
                match r {
                    Ok(k) => {
                        let n = k.hits.len();
                        out.keyword = Some(k);
                        LaneState::Ok { ms: t, candidates: n }
                    }
                    Err(e) => LaneState::Failed { error: e.to_string() },
                },
            ),
            Msg::Dense(r, t) => (
                Lane::Dense,
                match r {
                    Ok(d) => {
                        let n = d.hits.len();
                        out.dense = Some(d);
                        LaneState::Ok { ms: t, candidates: n }
                    }
                    Err(e) => LaneState::Failed { error: e },
                },
            ),
            Msg::Exact(r, t) => (
                Lane::Exact,
                match r {
                    Ok(x) => {
                        let n = x.matches.len();
                        out.exact = Some(x);
                        LaneState::Ok { ms: t, candidates: n }
                    }
                    Err(e) => LaneState::Failed { error: e.to_string() },
                },
            ),
        };
        pending.retain(|l| *l != lane);
        out.reports.push(LaneReport { lane, state });
    }
    for lane in pending {
        out.reports.push(LaneReport { lane, state: LaneState::TimedOut });
    }
    for (lane, reason) in skipped {
        out.reports.push(LaneReport { lane, state: LaneState::Skipped { reason } });
    }
    out.reports.sort_by_key(|r| r.lane);
    out
}

#[cfg(test)]
mod names_tests {
    use super::names;

    #[test]
    fn names_are_capitalised_words_after_the_first() {
        assert_eq!(
            names("Who runs Orsolya Vandermeer's team at the (Tarrow) plant?"),
            vec!["Orsolya", "Vandermeer", "Tarrow"]
        );
        assert!(names("What did the inspectors find?").is_empty());
        assert_eq!(names("is PTW-5521 open"), vec!["PTW-5521"]);
    }
}
