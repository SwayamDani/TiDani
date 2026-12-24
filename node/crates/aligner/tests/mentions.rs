//! File-name mentions and the cards of a response (RFC 0002 §10): a mention of a file above
//! the grant's level is indistinguishable from a mention of a name that exists nowhere, and a
//! mention at or below the level pins the search; schema cards come only from files among the
//! results returned.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, missing_docs)]

mod common;

use aligner::handler::Handler;
use common::*;
use serde_json::json;

const HIGH: &str = "ZQXHIGHNAME_plan.txt";
const HIGH_CSV: &str = "ZQXHIGHSHEET_pay.csv";

struct Rig {
    _dir: tempfile::TempDir,
    handler: Handler,
    _ing: std::sync::Arc<aligner::ingestor::Ingestor>,
}

fn rig() -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let data = dir.path().join("data");
    std::fs::create_dir_all(data.join("vault")).unwrap();
    std::fs::create_dir_all(data.join("open")).unwrap();
    // The word every file shares; the high files say more of it than the low ones.
    std::fs::write(
        data.join("open/low_notes.txt"),
        "The harbour ledger names the zebrafinch twice. zebrafinch zebrafinch.\n",
    )
    .unwrap();
    std::fs::write(data.join("open/low_other.txt"), "A second page of zebrafinch sightings for the harbour.\n")
        .unwrap();
    std::fs::write(data.join("open/low_sheet.csv"), "region,count\nnorth,10\nsouth,20 zebrafinch\n").unwrap();
    std::fs::write(
        data.join("vault").join(HIGH),
        "The vault plan: zebrafinch zebrafinch zebrafinch zebrafinch zebrafinch.\n",
    )
    .unwrap();
    std::fs::write(data.join("vault").join(HIGH_CSV), "name,salary\nann,1\nbob,2 zebrafinch\n").unwrap();
    classify(&home, &[(&data.join("vault"), "H")]);
    let node = open(&home);
    node.registry.add(&data).unwrap();
    let ing = index_all(&node);
    Rig { _dir: dir, handler: Handler::new(node, None), _ing: ing }
}

fn with_mentions(base: serde_json::Value, mentions: &[&str]) -> serde_json::Value {
    let mut v = base;
    v["source_mentions"] = json!(mentions);
    v
}

/// The same request three ways: the high file's exact name, a name that exists nowhere, none.
#[test]
fn a_mention_above_the_level_answers_exactly_as_no_mention_in_every_mode() {
    let r = rig();
    let bases = [
        json!({"mode": "search", "query": "zebrafinch", "top_k": 5, "query_type": "keyword", "verticals": ["text", "code", "tabular"]}),
        json!({"mode": "search", "query": "zebrafinch", "top_k": 5, "query_type": "keyword", "verticals": ["tabular"]}),
        json!({"mode": "sources", "query": "zebrafinch", "top_k": 5, "query_type": "keyword"}),
        json!({"mode": "schema", "query": "zebrafinch", "top_k": 5}),
        json!({"mode": "schema", "query": "", "top_k": 5, "schema_opts": {"full": true}}),
        json!({"mode": "sql", "query": "x", "top_k": 5, "sql": "SELECT * FROM no_such_table"}),
        json!({"mode": "sql", "query": "x", "top_k": 5, "sql": "DROP TABLE x"}),
    ];
    for level in ["B", "G"] {
        for base in &bases {
            let none = ask(&r.handler, level, &request(base.clone()));
            let ghost = ask(&r.handler, level, &request(with_mentions(base.clone(), &["no-such-file-anywhere.txt"])));
            let high = ask(
                &r.handler,
                level,
                &request(with_mentions(
                    base.clone(),
                    &[HIGH, HIGH_CSV, &HIGH.to_lowercase(), &format!("vault/{HIGH}")],
                )),
            );
            assert_eq!(none, ghost, "level {level}, {base}");
            assert_eq!(none, high, "level {level}: a mention of a file above the level changed the answer: {base}");
            let text = format!("{none:?}{ghost:?}{high:?}");
            assert!(!text.contains("ZQXHIGH"), "level {level}: a name above the level appears: {base}");
            if let Ok(o) = &none {
                assert_eq!(
                    (o.results.len(), o.source_names.len()),
                    (high.as_ref().unwrap().results.len(), high.as_ref().unwrap().source_names.len()),
                    "the access record's counts"
                );
            }
        }
    }
    // The searches did return something below the level (the comparison is not of empties).
    let o = ask(&r.handler, "B", &request(bases[0].clone())).unwrap();
    assert!(!o.results.is_empty());
}

#[test]
fn at_or_above_the_level_a_mention_pins_the_search() {
    let r = rig();
    let base = json!({"mode": "search", "query": "zebrafinch", "top_k": 5, "query_type": "keyword", "verticals": ["text", "code"]});
    let plain = ask(&r.handler, "H", &request(base.clone())).unwrap();
    assert!(
        plain.results.iter().any(|c| c.source.ends_with("low_notes.txt"))
            || plain.results.iter().any(|c| c.source.ends_with(HIGH))
    );
    let pinned = ask(&r.handler, "H", &request(with_mentions(base.clone(), &[HIGH]))).unwrap();
    assert!(!pinned.results.is_empty());
    assert!(
        pinned.results.iter().all(|c| c.source.ends_with(HIGH)),
        "{:?}",
        pinned.results.iter().map(|c| &c.source).collect::<Vec<_>>()
    );
    // By relative path and case-insensitively, and a low file by name.
    let by_rel = ask(&r.handler, "H", &request(with_mentions(base.clone(), &["VAULT/zqxhighname_plan.TXT"]))).unwrap();
    assert_eq!(by_rel, pinned);
    let low = ask(&r.handler, "H", &request(with_mentions(base.clone(), &["low_other.txt"]))).unwrap();
    assert!(!low.results.is_empty() && low.results.iter().all(|c| c.source.ends_with("low_other.txt")));
    // Sources mode pins too.
    let names = ask(
        &r.handler,
        "H",
        &request(with_mentions(
            json!({"mode": "sources", "query": "zebrafinch", "top_k": 5, "query_type": "keyword"}),
            &["low_notes.txt"],
        )),
    )
    .unwrap();
    assert!(names.source_names.iter().all(|n| n.ends_with("low_notes.txt")));
    // Below the level the same mention is a name that is not there: the unpinned answer.
    let below = ask(&r.handler, "B", &request(with_mentions(base.clone(), &[HIGH]))).unwrap();
    assert_eq!(below, ask(&r.handler, "B", &request(base)).unwrap());
}

#[test]
fn a_pinned_file_is_found_even_when_k_ranks_other_files_first() {
    let r = rig();
    let base =
        json!({"mode": "search", "query": "zebrafinch", "top_k": 1, "query_type": "keyword", "verticals": ["text"]});
    let plain = ask(&r.handler, "B", &request(base.clone())).unwrap();
    assert_eq!(plain.results.len(), 1);
    let target = if plain.results[0].source.ends_with("low_notes.txt") { "low_other.txt" } else { "low_notes.txt" };
    let pinned = ask(&r.handler, "B", &request(with_mentions(base, &[target]))).unwrap();
    assert_eq!(pinned.results.len(), 1, "cut to k");
    assert!(pinned.results[0].source.ends_with(target));
}

#[test]
fn cards_come_only_from_files_among_the_results_returned() {
    let r = rig();
    // k = 1 keeps one text hit; the sheet (a different file) is not among them: no card.
    let small = json!({"mode": "search", "query": "zebrafinch", "top_k": 1, "query_type": "keyword", "verticals": ["text", "tabular"]});
    let o = ask(&r.handler, "B", &request(small)).unwrap();
    assert_eq!(o.results.len(), 1, "{:?}", o.results);
    if !o.results[0].source.ends_with("low_sheet.csv") {
        assert!(
            o.results.iter().all(|c| c.chunk_id != "table:" && !c.chunk_id.starts_with("table:")),
            "a card for a file that ranked below k: {:?}",
            o.results
        );
    }
    // With room for every hit, the sheet is among them and its card follows.
    let wide = json!({"mode": "search", "query": "zebrafinch", "top_k": 10, "query_type": "keyword", "verticals": ["text", "tabular"]});
    let o = ask(&r.handler, "B", &request(wide)).unwrap();
    assert!(
        o.results.iter().any(|c| c.source.ends_with("low_sheet.csv") && c.chunk_id.starts_with("table:")),
        "{:?}",
        o.results
    );
    // Tabular alone: the top k of one search decides.
    let only = json!({"mode": "search", "query": "zebrafinch", "top_k": 10, "query_type": "keyword", "verticals": ["tabular"]});
    let o = ask(&r.handler, "B", &request(only)).unwrap();
    assert!(o.results.iter().all(|c| c.chunk_id.starts_with("table:")) && !o.results.is_empty(), "{:?}", o.results);
    // `schema` with `full` is the explicit request for every table at the level.
    let full = ask(
        &r.handler,
        "B",
        &request(json!({"mode": "schema", "query": "", "top_k": 5, "schema_opts": {"full": true}})),
    )
    .unwrap();
    assert!(full.results[0].text.contains("count"));
}
