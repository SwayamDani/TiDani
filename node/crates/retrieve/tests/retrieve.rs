#![allow(missing_docs, clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::*;
use retrieve::*;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

fn env() -> Env {
    let e = Env::new();
    corpus(&e);
    e
}

fn files(r: &Response) -> Vec<String> {
    r.hits().map(|h| h.file.clone()).collect()
}

#[test]
fn answers_with_verified_passages() {
    let e = env();
    let r = e.retriever(Some(Arc::new(FakeEmbedder::new())));
    let resp = r.retrieve(&Request::new("how much did the budget grow", 0)).unwrap();
    let text = resp.list(Vertical::Text).unwrap();
    assert_eq!(text.status, Status::Ok, "{resp:#?}");
    let top = &text.results[0];
    assert_eq!(top.file, "notes/budget.md");
    assert!(top.score >= resp.floor);
    let body = std::fs::read_to_string(e.root.join(&top.file)).unwrap();
    for p in &top.passages {
        assert_eq!(&body[p.file_start..p.file_end], p.text);
        assert!(p.text.contains("budget"));
    }
    assert_eq!(resp.floor_model, FloorModel::Full);
}

#[test]
fn level_filter_holds_in_results_and_probes() {
    let e = env();
    let r = e.retriever(Some(Arc::new(FakeEmbedder::new())));
    for q in ["xylophone merger budget", "what is PRJ-7781-ZZ", r#""xylophone budget is held""#, "budget"] {
        let resp = r.retrieve(&Request::new(q, 0)).unwrap();
        assert!(resp.hits().all(|h| h.level <= 0 && !h.file.starts_with("secret/")), "{q}: {:?}", files(&resp));
        let mut wide = Request::new(q, 0);
        wide.k = 50;
        let resp = r.retrieve(&wide).unwrap();
        assert!(resp.hits().all(|h| !h.file.starts_with("secret/")));
    }
    // Only the level-5 file knows these words: nothing at level 0.
    for q in ["xylophone Contoso escrow", "PRJ-7781-ZZ"] {
        let p = r.probe(&ProbeRequest::new(q, 0)).unwrap();
        assert_eq!(p.status, ProbeStatus::NoMatch, "{q}: {p:?}");
        assert_eq!(p.above_floor, 0, "{q}");
        assert!(!p.exact_match);
        let resp = r.retrieve(&Request::new(q, 0)).unwrap();
        assert_eq!(resp.list(Vertical::Text).unwrap().status, Status::NoMatch);
        // At level 5 the same questions match.
        let p5 = r.probe(&ProbeRequest::new(q, 5)).unwrap();
        assert_eq!(p5.status, ProbeStatus::Match, "{q}: {p5:?}");
        assert!(p5.above_floor >= 1);
        let resp5 = r.retrieve(&Request::new(q, 5)).unwrap();
        assert_eq!(resp5.hits().next().unwrap().file, "secret/merger.txt");
    }
}

#[test]
fn a_level_that_sees_nothing_answers_as_before_without_walking_postings() {
    // Every file sits above level 0 (a node not yet synced keeps new files at the top level).
    let e = Env::new();
    e.add("secret/merger.txt", "The xylophone budget is held in escrow for the Contoso merger.", 5);
    e.add("secret/plan.md", "Budget plan: the merger closes in March.", 5);
    let r = e.retriever(Some(Arc::new(FakeEmbedder::new())));
    assert!(!e.idx.reader().unwrap().any_visible(0).unwrap());
    assert!(e.idx.reader().unwrap().any_visible(5).unwrap());
    for q in ["xylophone Contoso budget", "budget merger March"] {
        let resp = r.retrieve(&Request::new(q, 0)).unwrap();
        assert_eq!(resp.hits().count(), 0, "{q}");
        assert_eq!(resp.list(Vertical::Text).unwrap().status, Status::NoMatch, "{q}");
        let p = r.probe(&ProbeRequest::new(q, 0)).unwrap();
        assert_eq!((p.status, p.above_floor), (ProbeStatus::NoMatch, 0), "{q}");
        // The level that can see them still finds them.
        let resp5 = r.retrieve(&Request::new(q, 5)).unwrap();
        assert!(resp5.hits().any(|h| h.file.starts_with("secret/")), "{q}: {:?}", files(&resp5));
    }
}

#[test]
fn stale_files_are_dropped_and_reported() {
    let e = env();
    let r = e.retriever(Some(Arc::new(FakeEmbedder::new())));
    // Edit the file after indexing: same words, different bytes.
    std::fs::write(
        e.root.join("notes/budget.md"),
        "Quarterly budget review, edited.\n\nThe budget grew by five percent.",
    )
    .unwrap();
    let resp = r.retrieve(&Request::new("how much did the budget grow", 0)).unwrap();
    assert!(resp.dropped.stale >= 1, "{:?}", resp.dropped);
    assert_eq!(resp.dropped.stale_files.len(), 1);
    assert!(resp.hits().all(|h| h.file != "notes/budget.md"));
    // Deleting the file entirely is also stale, never served.
    std::fs::remove_file(e.root.join("notes/garden.txt")).unwrap();
    let resp = r.retrieve(&Request::new("prune basil tomatoes", 0)).unwrap();
    assert!(resp.hits().all(|h| h.file != "notes/garden.txt"));
    assert!(resp.dropped.stale >= 1);
}

#[test]
fn identifier_outranks_loosely_related_hits() {
    let e = env();
    let r = e.retriever(Some(Arc::new(FakeEmbedder::new())));
    let mut req = Request::new(
        "error handling in the parser: errors are reported with context and the parser recovers at the next line, ERR_PARSE_0042",
        0,
    );
    req.verticals = vec![Vertical::Text, Vertical::Code];
    let resp = r.retrieve(&req).unwrap();
    let code = resp.list(Vertical::Code).unwrap();
    assert_eq!(code.results[0].file, "src/parser.rs");
    assert_eq!(code.results[0].signals.exact, Some(ExactKind::Identifier));
    // The identifier is in a code file; the text list holds only loose hits.
    let text = resp.list(Vertical::Text).unwrap();
    assert!(text.results.iter().all(|h| h.signals.exact.is_none()));

    // In one fused list: with the shipped Lift rule, nothing above the
    // identifier match is a dense-only hit or has less keyword evidence.
    let far = || Instant::now() + Duration::from_secs(5);
    let lifted = r.rank(&req.question, 0, QueryType::Auto, far(), true);
    let at = lifted.candidates.iter().position(|s| s.candidate.exact.is_some()).unwrap();
    let mine = lifted.candidates[at].candidate.keyword.map(|k| k.1).unwrap();
    for s in &lifted.candidates[..at] {
        let k = s.candidate.keyword.expect("a dense-only hit outranks the identifier");
        assert!(k.1 >= mine);
    }
    // Off: plain fusion; Tier: first, whatever the rest says.
    let with = |policy: ExactPolicy| {
        let mut cfg = test_config();
        cfg.exact = policy;
        Retriever::new(e.idx.clone(), Some(Arc::new(FakeEmbedder::new()) as Arc<dyn QueryEmbedder>), cfg)
    };
    let off = with(ExactPolicy::Off).rank(&req.question, 0, QueryType::Auto, far(), true);
    assert!(off.candidates.iter().all(|s| s.candidate.exact.is_none()));
    let tier = with(ExactPolicy::Tier).rank(&req.question, 0, QueryType::Auto, far(), true);
    assert!(tier.candidates[0].candidate.exact.is_some());
    // The identifier match sits lower without the rule than with it.
    let chunk = lifted.candidates[at].candidate.chunk_id;
    let off_at = off.candidates.iter().position(|s| s.candidate.chunk_id == chunk).unwrap();
    assert!(off_at >= at);
}

#[test]
fn quoted_phrase_is_verified_word_order() {
    let e = env();
    let r = e.retriever(Some(Arc::new(FakeEmbedder::new())));
    let resp = r.retrieve(&Request::new(r#"logo "red green blue""#, 0)).unwrap();
    let top = &resp.list(Vertical::Text).unwrap().results[0];
    assert_eq!(top.signals.exact, Some(ExactKind::Phrase));
    assert!(top.passages.iter().any(|p| p.text.contains("red green blue")));
    // The paragraph with the same words in another order is not a phrase hit.
    assert!(resp
        .hits()
        .filter(|h| h.signals.exact == Some(ExactKind::Phrase))
        .all(|h| h.passages.iter().any(|p| p.text.contains("red green blue"))));
}

#[test]
fn a_phrase_of_stop_words_is_found_by_search_and_gives_a_probe_no_exact_signal() {
    let e = env();
    let r = e.retriever(Some(Arc::new(FakeEmbedder::new())));
    // The index stores no stop words. A search verifies the phrase against the text, so it still finds it.
    let resp = r.retrieve(&Request::new(r#""for the""#, 0)).unwrap();
    let phrase: Vec<&str> =
        resp.hits().filter(|h| h.signals.exact == Some(ExactKind::Phrase)).map(|h| h.file.as_str()).collect();
    assert_eq!(phrase, ["notes/budget.md"], "{resp:#?}");
    // A probe reads no text, so it cannot tell which chunks hold the phrase and claims no exact match.
    let p = r.probe(&ProbeRequest::new(r#""for the""#, 0)).unwrap();
    assert!(!p.exact_match, "{p:?}");
}

#[test]
fn fusion_is_deterministic() {
    let e = env();
    let r = e.retriever(Some(Arc::new(FakeEmbedder::new())));
    let key = |resp: &Response| {
        resp.hits()
            .map(|h| (h.chunk_id, h.score.to_bits(), h.signals.fused.to_bits(), h.passages.clone()))
            .collect::<Vec<_>>()
    };
    for q in ["parser errors recover", "budget hosting support", "basil"] {
        let mut req = Request::new(q, 0);
        req.k = 20;
        let a = key(&r.retrieve(&req).unwrap());
        for _ in 0..3 {
            assert_eq!(a, key(&r.retrieve(&req).unwrap()), "{q}");
        }
        for f in [Fusion::Rrf { k: 60.0 }, Fusion::Weighted { keyword: 0.5 }] {
            let mut cfg = test_config();
            cfg.fusion = f;
            let rr = Retriever::new(e.idx.clone(), Some(Arc::new(FakeEmbedder::new()) as Arc<dyn QueryEmbedder>), cfg);
            let x = key(&rr.retrieve(&req).unwrap());
            assert_eq!(x, key(&rr.retrieve(&req).unwrap()));
        }
    }
}

#[test]
fn nonsense_is_refused() {
    let e = env();
    let r = e.retriever(Some(Arc::new(FakeEmbedder::new())));
    for q in ["qwzx vblorp frantzig", "zzyzx quuxle", "flibbertigibbet snorkack wrackspurt"] {
        let resp = r.retrieve(&Request::new(q, 5)).unwrap();
        for l in &resp.lists {
            assert_eq!(l.status, Status::NoMatch, "{q}: {resp:#?}");
            assert!(l.results.is_empty());
        }
        assert!(resp.confidence < resp.floor);
        let p = r.probe(&ProbeRequest::new(q, 5)).unwrap();
        assert_eq!(p.status, ProbeStatus::NoMatch);
        assert_eq!(p.above_floor, 0);
    }
}

#[test]
fn byte_caps_hold() {
    let e = env();
    let r = e.retriever(Some(Arc::new(FakeEmbedder::new())));
    let mut req = Request::new("parser errors context recovers line", 0);
    req.k = 20;
    req.caps = Caps { passage_bytes: 40, result_bytes: 60, total_bytes: 200, whole_chunk: false };
    let resp = r.retrieve(&req).unwrap();
    let mut total = 0;
    for h in resp.hits() {
        let b: usize = h.passages.iter().map(|p| p.text.len()).sum();
        assert!(b <= 60, "{b}");
        total += b;
    }
    assert!(total <= 200);
    assert!(resp.truncated.bytes, "twelve matching notes cannot fit in 200 bytes");
    assert!(resp.hits().count() >= 2);

    // Whole chunk: the passage is the chunk.
    let mut req = Request::new("tomatoes sun", 0);
    req.caps.whole_chunk = true;
    let resp = r.retrieve(&req).unwrap();
    let h = resp.hits().next().unwrap();
    assert_eq!(h.passage_mode, PassageMode::Whole);
    assert_eq!(h.passages[0].text, "Tomatoes need full sun and regular watering.");
}

#[test]
fn slow_dense_lane_is_dropped_not_fatal() {
    let e = env();
    let emb = Arc::new(FakeEmbedder::slow(Duration::from_millis(800)));
    let r = e.retriever(Some(emb.clone()));
    let mut req = Request::new("how much did the budget grow", 0);
    req.budget_ms = 150;
    let t = Instant::now();
    let resp = r.retrieve(&req).unwrap();
    assert!(t.elapsed() < Duration::from_millis(600), "{:?}", t.elapsed());
    let dense = resp.lanes.iter().find(|l| l.lane == Lane::Dense).unwrap();
    assert_eq!(dense.state, LaneState::TimedOut);
    assert_eq!(resp.floor_model, FloorModel::KeywordOnly);
    assert_eq!(resp.list(Vertical::Text).unwrap().status, Status::Ok);
    assert_eq!(resp.hits().next().unwrap().file, "notes/budget.md");
    // Probe, same: bounded and still answers from the keyword lane.
    let mut p = ProbeRequest::new("how much did the budget grow", 0);
    p.budget_ms = 100;
    let t = Instant::now();
    let pr = r.probe(&p).unwrap();
    assert!(t.elapsed() < Duration::from_millis(500));
    assert_eq!(pr.dense, ProbeLane::TimedOut);
    assert_eq!(pr.status, ProbeStatus::Match);
}

#[test]
fn query_types_and_unsupported_vertical() {
    let e = env();
    let emb = Arc::new(FakeEmbedder::new());
    let r = e.retriever(Some(emb.clone()));
    let mut req = Request::new("budget gr*", 0);
    req.query_type = QueryType::Keyword;
    req.verticals = vec![Vertical::Text, Vertical::Tabular];
    let resp = r.retrieve(&req).unwrap();
    assert_eq!(emb.query_calls.load(Ordering::SeqCst), 0, "keyword mode never embeds");
    assert_eq!(emb.passage_calls.load(Ordering::SeqCst), 0);
    assert_eq!(resp.list(Vertical::Tabular).unwrap().status, Status::Unsupported);
    assert_eq!(resp.list(Vertical::Text).unwrap().results[0].file, "notes/budget.md");
    assert!(resp.list(Vertical::Code).is_none());

    let mut req = Request::new("how much did the budget grow", 0);
    req.query_type = QueryType::Semantic;
    let resp = r.retrieve(&req).unwrap();
    assert!(resp.hits().all(|h| h.signals.dense_rank.is_some()));

    // No embedder: auto degrades to keyword, reported.
    let r0 = e.retriever(None);
    let resp = r0.retrieve(&Request::new("how much did the budget grow", 0)).unwrap();
    assert_eq!(resp.floor_model, FloorModel::KeywordOnly);
    assert!(resp
        .lanes
        .iter()
        .any(|l| l.lane == Lane::Dense && l.state == LaneState::Skipped { reason: "no_embedder" }));
    assert_eq!(resp.hits().next().unwrap().file, "notes/budget.md");
    assert_ne!(resp.hits().next().unwrap().passage_mode, PassageMode::Dense);

    let only_tab = Request { verticals: vec![Vertical::Tabular], ..Request::new("budget", 0) };
    let resp = r.retrieve(&only_tab).unwrap();
    assert_eq!(resp.lists[0].status, Status::Unsupported);
    assert!(r.retrieve(&Request { k: 0, ..Request::new("x", 0) }).is_err());
    assert!(r.retrieve(&Request::new("   ", 0)).is_err());
}

#[test]
fn probe_carries_no_content() {
    let e = env();
    let r = e.retriever(Some(Arc::new(FakeEmbedder::new())));
    let p = r.probe(&ProbeRequest::new("parser ERR_PARSE_0042 budget", 0)).unwrap();
    assert_eq!(p.status, ProbeStatus::Match);
    let json = serde_json::to_value(p).unwrap();
    let obj = json.as_object().unwrap();
    let keys: Vec<&str> = obj.keys().map(|k| k.as_str()).collect();
    let mut sorted = keys.clone();
    sorted.sort();
    assert_eq!(
        sorted,
        vec![
            "above_floor",
            "confidence",
            "dense",
            "elapsed_ms",
            "exact",
            "exact_match",
            "floor",
            "floor_model",
            "keyword",
            "lanes_agree",
            "status"
        ]
    );
    for v in obj.values() {
        assert!(v.is_number() || v.is_boolean() || v.is_string());
        if let Some(s) = v.as_str() {
            assert!(
                [
                    "ok",
                    "skipped",
                    "timed_out",
                    "failed",
                    "match",
                    "no_match",
                    "weak",
                    "unavailable",
                    "full",
                    "keyword_only"
                ]
                .contains(&s),
                "{s}"
            );
        }
    }
    // Vertical filter in a probe: the identifier lives in code only. Text
    // holds no match; the topic decision is the question's (the node does
    // hold its identifier), so text is at most weak, never a match.
    let mut text_only = ProbeRequest::new("ERR_PARSE_0042", 0);
    text_only.verticals = vec![Vertical::Text];
    let pt = r.probe(&text_only).unwrap();
    assert_ne!(pt.status, ProbeStatus::Match);
    assert_eq!(pt.above_floor, 0);
    let mut code_only = ProbeRequest::new("ERR_PARSE_0042", 0);
    code_only.verticals = vec![Vertical::Code];
    let pc = r.probe(&code_only).unwrap();
    assert_eq!(pc.status, ProbeStatus::Match);
    assert!(pc.exact_match);
}

#[test]
fn shipped_floor_without_a_model_refuses_nonsense_and_answers_a_real_question() {
    // The shipped calibration's dense weights belong to the real model, so
    // without it the keyword-only weights and floor apply.
    let e = env();
    let r = Retriever::new(e.idx.clone(), None, Config::default());
    let resp = r.retrieve(&Request::new("how much did the budget grow", 0)).unwrap();
    assert_eq!(resp.floor_model, FloorModel::KeywordOnly);
    assert_eq!(resp.list(Vertical::Text).unwrap().status, Status::Ok, "{resp:#?}");
    assert_eq!(resp.hits().next().unwrap().file, "notes/budget.md");
    for q in ["qwzx vblorp frantzig", "flibbertigibbet snorkack wrackspurt"] {
        let resp = r.retrieve(&Request::new(q, 5)).unwrap();
        assert!(resp.lists.iter().all(|l| l.status == Status::NoMatch), "{q}");
        assert_eq!(r.probe(&ProbeRequest::new(q, 5)).unwrap().status, ProbeStatus::NoMatch);
    }
}

#[test]
fn snake_case_identifier_is_found_by_name_and_by_its_words() {
    let e = env();
    e.add(
        "src/retry.py",
        "import time\n\nithithmor_retry_budget = 7\n\ndef call_with_retries(fn):\n    # give up after ithithmor_retry_budget attempts\n    for _ in range(ithithmor_retry_budget):\n        try:\n            return fn()\n        except OSError:\n            time.sleep(1)\n",
        0,
    );
    let r = e.retriever(Some(Arc::new(FakeEmbedder::new())));
    for q in [
        "ithithmor_retry_budget",
        "what is the value of ithithmor_retry_budget?",
        "where is the ithithmor_retry_budget defined",
        "what is the ithithmor retry budget",
    ] {
        let mut req = Request::new(q, 0);
        req.verticals = vec![Vertical::Text, Vertical::Code];
        let resp = r.retrieve(&req).unwrap();
        let top: Vec<String> = resp.hits().map(|h| h.file.clone()).collect();
        assert!(top.iter().any(|f| f == "src/retry.py"), "{q}: {top:?}\n{resp:#?}");
        let code = resp.list(Vertical::Code).unwrap();
        assert_eq!(code.status, Status::Ok, "{q}");
        assert_eq!(code.results[0].file, "src/retry.py", "{q}: {top:?}");
    }
}
