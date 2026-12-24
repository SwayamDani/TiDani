#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, missing_docs)]
//! Passage selection, offline.

use ingest::passage::{query_terms, select, select_dense, PassageOptions};
use proptest::prelude::*;
use std::collections::HashSet;
use swarm_tokenizer::tokenize_document;

fn terms(t: &str) -> HashSet<String> {
    tokenize_document(t).into_iter().map(|t| t.term).collect()
}

fn filler(n: usize) -> String {
    (0..n).map(|i| format!("The committee reviewed routine matter number {i} without objection. ")).collect()
}

#[test]
fn finds_the_answer_sentence_and_reports_positions() {
    let chunk =
        format!("{}The Zephyrine launch was moved to 14 March 2031 after the review. {}", filler(10), filler(10));
    let s = select(&chunk, "When was the Zephyrine launch moved to?", &PassageOptions::default());
    assert!(!s.whole);
    assert!(s.bytes() <= 600);
    let texts = s.texts(&chunk);
    assert!(texts.iter().any(|t| t.contains("14 March 2031")), "{texts:?}");
    for p in &s.passages {
        assert!(chunk.is_char_boundary(p.start) && chunk.is_char_boundary(p.end));
    }
}

#[test]
fn small_chunk_is_returned_whole() {
    let s = select("  Short chunk.  ", "anything", &PassageOptions::default());
    assert!(s.whole);
    assert_eq!(s.texts("  Short chunk.  "), vec!["Short chunk."]);
}

#[test]
fn scattered_terms_are_all_kept() {
    let chunk = format!(
        "Alpha protocol starts here. {}Bravo checkpoint is in the middle. {}Charlie ends it.",
        filler(8),
        filler(8)
    );
    let s = select(&chunk, "alpha bravo charlie", &PassageOptions::default());
    let got: HashSet<String> = s.texts(&chunk).iter().flat_map(|t| terms(t)).collect();
    for t in ["alpha", "bravo", "charlie"] {
        assert!(got.contains(t), "{t} missing: {:?}", s.texts(&chunk));
    }
    // Bounded: main window plus one short unit per extra term.
    assert!(s.bytes() <= 600 + 2 * 300, "{}", s.bytes());
    assert!(s.passages.len() >= 2);
}

#[test]
fn code_chunks_select_lines() {
    let mut chunk = String::new();
    for i in 0..60 {
        chunk.push_str(&format!("    let value_{i} = compute(input, {i});\n"));
    }
    chunk.push_str("    let retry_budget = MAX_RETRIES * 2;\n");
    let s = select(&chunk, "retry_budget", &PassageOptions { code: true, ..Default::default() });
    assert!(s.texts(&chunk).iter().any(|t| t.contains("retry_budget = MAX_RETRIES")));
}

#[test]
fn dense_rescoring_uses_the_callback() {
    let chunk = format!("{}Paris is the capital of France. {}", filler(10), filler(10));
    // A fake embedder: 1-d "vectors", high for the text that mentions France.
    let q = vec![1.0f32];
    let mut calls = 0;
    let s = select_dense(&chunk, "Which city governs the French state?", &PassageOptions::default(), &q, |texts| {
        calls += 1;
        Ok(texts.iter().map(|t| vec![if t.contains("France") { 1.0 } else { 0.0 }]).collect())
    })
    .unwrap();
    assert_eq!(calls, 1);
    assert!(s.texts(&chunk).iter().any(|t| t.contains("Paris")));
}

#[test]
fn stop_words_are_not_query_terms() {
    let q: Vec<String> = query_terms("What is the aperture of the main telescope?").into_iter().map(|t| t.0).collect();
    assert_eq!(q, vec!["aperture", "main", "telescope"]);
}

fn arb_chunk() -> impl Strategy<Value = String> {
    let word = prop_oneof![
        "[a-z]{2,9}".prop_map(|s| s + " "),
        Just(". ".to_string()),
        Just("\n".to_string()),
        Just("\n\n".to_string()),
        Just("- item ".to_string()),
        Just("| cell | cell |\n".to_string()),
        Just("中文句子。".to_string()),
        Just("getUserName ".to_string()),
        "[a-z]{40,200}".prop_map(|s| s + " "),
    ];
    proptest::collection::vec(word, 0..400).prop_map(|v| v.concat())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(300))]

    #[test]
    fn passages_keep_every_query_term_in_the_chunk(
        chunk in arb_chunk(),
        qwords in proptest::collection::vec("[a-z]{2,9}", 1..6),
        pick in proptest::collection::vec(any::<prop::sample::Index>(), 0..4),
        max_bytes in 80usize..800,
        code in any::<bool>(),
    ) {
        // Mix in words that really are in the chunk.
        let chunk_words: Vec<&str> = chunk.split_whitespace().collect();
        let mut q = qwords.join(" ");
        for p in &pick {
            if !chunk_words.is_empty() {
                q.push(' ');
                q.push_str(p.get(&chunk_words));
            }
        }
        let opts = PassageOptions { max_bytes, code };
        let s = select(&chunk, &q, &opts);
        let in_chunk = terms(&chunk);
        let got: HashSet<String> = s.texts(&chunk).iter().flat_map(|t| terms(t)).collect();
        for (t, _) in query_terms(&q) {
            if in_chunk.contains(&t) {
                prop_assert!(got.contains(&t), "term {t} lost; query {q:?}");
            }
        }
        let mut last = 0;
        for p in &s.passages {
            prop_assert!(p.start >= last && p.start < p.end && p.end <= chunk.len());
            prop_assert!(chunk.is_char_boundary(p.start) && chunk.is_char_boundary(p.end));
            last = p.end;
        }
        if !s.whole {
            let nterms = query_terms(&q).len();
            prop_assert!(s.bytes() <= max_bytes + nterms * (max_bytes / 2).max(16) + 8);
        }
    }
}
