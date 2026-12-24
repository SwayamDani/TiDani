#![allow(missing_docs, clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::*;
use retrieve::*;
use std::sync::atomic::Ordering;
use std::sync::Arc;

/// SWA-21: dense passage selection embeds several passages per result, so it
/// runs for the best `dense_passage_results` results only.
#[test]
fn dense_passage_selection_is_capped_to_the_best_results() {
    let e = Env::new();
    for i in 0..6 {
        let text = format!(
            "Zebra stripes number {i} are a field note. The herd moved at dawn. Water was scarce near camp {i}. \
             Guides logged the zebra herd size daily. Predators watched from the ridge. \
             Rain returned late in the season. The zebra stripes help against flies."
        );
        e.add(&format!("zebra/{i}.md"), &text, 0);
    }
    let run = |cap: usize| {
        let emb = Arc::new(FakeEmbedder::new());
        let cfg = Config { dense_passage_results: cap, ..test_config() };
        let r = Retriever::new(e.idx.clone(), Some(emb.clone() as Arc<dyn QueryEmbedder>), cfg);
        let mut req = Request::new("zebra stripes herd", 0);
        req.k = 6;
        req.caps = Caps { passage_bytes: 60, result_bytes: 4_000, total_bytes: 32_000, whole_chunk: false };
        let resp = r.retrieve(&req).unwrap();
        (resp, emb.passage_calls.load(Ordering::SeqCst))
    };
    let (resp, calls) = run(2);
    assert!(resp.hits().count() >= 4, "{resp:#?}");
    let dense = resp.hits().filter(|h| h.passage_mode == PassageMode::Dense).count();
    assert_eq!(dense, 2, "only the best two results are chosen densely");
    assert_eq!(calls, 2, "one batched embedding call per dense result");
    assert_eq!(resp.timings.dense_selects, 2);
    assert!(resp.hits().skip(2).all(|h| h.passage_mode == PassageMode::Keyword));

    let (resp, calls) = run(usize::MAX);
    assert_eq!(resp.hits().filter(|h| h.passage_mode == PassageMode::Dense).count(), resp.hits().count());
    assert_eq!(calls, resp.hits().count());
}
