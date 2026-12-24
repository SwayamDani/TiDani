#![allow(missing_docs, clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::*;
use retrieve::*;
use std::sync::Arc;

fn env() -> Env {
    let e = Env::new();
    corpus(&e);
    e
}

/// The three states (README, "Relevance floor"): a question sharing only a
/// little with the node is `weak` (results returned, all flagged), one that
/// names something the node has never seen is `no_match`, a clear answer is
/// a `match`.
#[test]
fn three_states() {
    let e = env();
    let r = e.retriever(Some(Arc::new(FakeEmbedder::new())));

    // Weak: one ordinary word in common with the garden notes, nothing that
    // clears the floor.
    let q = "should the sun matter for my holiday plans";
    let resp = r.retrieve(&Request::new(q, 0)).unwrap();
    assert_eq!(resp.state, MatchState::Weak, "{resp:#?}");
    let text = resp.list(Vertical::Text).unwrap();
    assert_eq!(text.status, Status::Ok);
    assert!(!text.results.is_empty());
    assert!(resp.hits().all(|h| !h.above_floor));
    let p = r.probe(&ProbeRequest::new(q, 0)).unwrap();
    assert_eq!(p.status, ProbeStatus::Weak);
    assert_eq!(p.above_floor, 0);

    // No match: the same weak overlap, but the question names something the
    // node has never indexed.
    let q = "should the sun matter for the Quorlabian Senate";
    let resp = r.retrieve(&Request::new(q, 0)).unwrap();
    assert_eq!(resp.state, MatchState::NoMatch, "{resp:#?}");
    assert!(resp.hits().next().is_none());
    assert_eq!(r.probe(&ProbeRequest::new(q, 0)).unwrap().status, ProbeStatus::NoMatch);

    // A name visible only above the caller's level counts as absent: at
    // level 0 "Contoso" is unknown, at level 5 it is not.
    let q = "should the sun matter for my holiday plans with Contoso";
    assert_eq!(r.retrieve(&Request::new(q, 0)).unwrap().state, MatchState::NoMatch);
    assert_ne!(r.retrieve(&Request::new(q, 5)).unwrap().state, MatchState::NoMatch);

    // Match.
    let resp = r.retrieve(&Request::new("how much did the budget grow", 0)).unwrap();
    assert_eq!(resp.state, MatchState::Match);
    assert!(resp.hits().next().unwrap().above_floor);
}

/// A dense cosine at or above `dense_match` is a match even when the
/// keyword evidence alone leaves the question weak; the keyword-only model
/// never uses it.
#[test]
fn strong_dense_score_clears_the_floor_on_its_own() {
    let e = env();
    let q = "should the sun matter for my holiday plans";
    let mut cfg = test_config();
    let retriever = |cfg: &Config| Retriever::new(e.idx.clone(), Some(Arc::new(FakeEmbedder::new())), cfg.clone());
    let weak = retriever(&cfg).retrieve(&Request::new(q, 0)).unwrap();
    assert_eq!(weak.state, MatchState::Weak);
    let best_cos = weak.hits().filter_map(|h| h.signals.cosine).fold(f64::MIN, f64::max) as f32;
    cfg.calibration.dense_match = best_cos - 1e-3;
    let resp = retriever(&cfg).retrieve(&Request::new(q, 0)).unwrap();
    assert_eq!(resp.state, MatchState::Match, "{resp:#?}");
    assert!(resp.hits().any(|h| h.above_floor && h.score < resp.floor));
    let mut kw = Request::new(q, 0);
    kw.query_type = QueryType::Keyword;
    assert_ne!(retriever(&cfg).retrieve(&kw).unwrap().state, MatchState::Match);
}
