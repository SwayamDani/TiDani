#![allow(missing_docs, clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::*;
use retrieve::*;
use std::sync::Arc;

const Q: &str = "how much did the budget grow this quarter";

fn big() -> String {
    (0..6)
        .map(|i| format!("How much did the budget grow this quarter, note {i}: the budget grew this quarter by a lot."))
        .collect::<Vec<_>>()
        .join("\n\n")
}

fn retriever(env: &Env, max_per_file: usize) -> Retriever {
    let cfg = Config { max_per_file, ..test_config() };
    Retriever::new(env.idx.clone(), Some(Arc::new(FakeEmbedder::new())), cfg)
}

fn request_k(k: usize) -> Request {
    let mut req = Request::new(Q, 0);
    req.k = k;
    req
}

fn request() -> Request {
    request_k(4)
}

fn hits(resp: &Response) -> Vec<(String, i64)> {
    resp.list(Vertical::Text).unwrap().results.iter().map(|h| (h.file.clone(), h.chunk_id)).collect()
}

/// With the default cap one file has at most 2 of the 3 results and another
/// file gets a slot; without the cap the big file takes all 3.
#[test]
fn cap_gives_other_files_a_slot() {
    let e = Env::new();
    e.add("big.txt", &big(), 0);
    e.add("other.txt", "The budget grew by four percent.", 0);

    let capped = retriever(&e, 2).retrieve(&request_k(3)).unwrap();
    let f = hits(&capped);
    assert_eq!(f.len(), 3, "{capped:#?}");
    assert!(f.iter().filter(|x| x.0 == "big.txt").count() <= 2, "{f:?}");
    assert!(f.iter().any(|x| x.0 == "other.txt"), "{f:?}");

    let open = retriever(&e, 0).retrieve(&request_k(3)).unwrap();
    let f = hits(&open);
    assert_eq!(f.len(), 3, "{open:#?}");
    assert!(f.iter().all(|x| x.0 == "big.txt"), "{f:?}");
}

/// Only one file is indexed: the cap is a priority, so the list is still full
/// and its first two results are the two best-ranked.
#[test]
fn cap_backfills_when_nothing_else_matches() {
    let e = Env::new();
    e.add("big.txt", &big(), 0);

    let capped = hits(&retriever(&e, 2).retrieve(&request()).unwrap());
    assert_eq!(capped.len(), 4, "{capped:?}");
    assert!(capped.iter().all(|h| h.0 == "big.txt"));

    let open = hits(&retriever(&e, 0).retrieve(&request()).unwrap());
    assert_eq!(capped[0].1, open[0].1);
    assert_eq!(capped[1].1, open[1].1);
    let mut ids: Vec<i64> = capped.iter().map(|h| h.1).collect();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), 4);
}

/// The same request twice gives the same chunk ids in the same order.
#[test]
fn cap_is_deterministic() {
    let e = Env::new();
    e.add("big.txt", &big(), 0);
    e.add("other.txt", "The budget grew by four percent.", 0);
    let r = retriever(&e, 2);
    let a = hits(&r.retrieve(&request()).unwrap());
    let b = hits(&r.retrieve(&request()).unwrap());
    assert!(!a.is_empty());
    assert_eq!(a, b);
}
