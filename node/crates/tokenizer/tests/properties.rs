//! Property tests for the invariants the router relies on.
#![allow(missing_docs, clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use proptest::prelude::*;
use swarm_tokenizer::*;

/// Text biased toward the awkward characters, plus fully arbitrary text.
fn texty() -> impl Strategy<Value = String> {
    prop_oneof![
        ".{0,60}",
        "[a-zA-Z0-9_.@/:' -]{0,60}",
        "[A-Za-z0-9\u{4e00}-\u{4e20}\u{30a0}-\u{30b0}\u{0e01}-\u{0e10}\u{ff21}-\u{ff30}\u{ad}\u{200d} _.-]{0,40}",
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(2000))]

    #[test]
    fn never_panics(s in texty()) {
        let _ = tokenize_document(&s);
        let _ = tokenize_query(&s);
        let _ = is_identifier_like(&s);
    }

    #[test]
    fn normalisation_is_idempotent(s in texty()) {
        let n = normalize(&s);
        prop_assert_eq!(normalize(&n), n.clone());
        prop_assert_eq!(tokenize_document(&n), tokenize_document(&s));
    }

    #[test]
    fn fold_is_idempotent(s in texty()) {
        let f = fold(&s);
        prop_assert_eq!(fold(&f), f);
    }

    #[test]
    fn query_and_document_agree(s in texty()) {
        let doc: Vec<Token> = tokenize_document(&s);
        let q: Vec<Token> = tokenize_query(&s);
        let mut seen = std::collections::HashSet::new();
        let expect: Vec<Token> = doc.into_iter().filter(|t| seen.insert(t.term.clone())).collect();
        prop_assert_eq!(q, expect);
    }

    #[test]
    fn terms_are_clean(s in texty()) {
        let norm = normalize(&s);
        for t in tokenize_document(&s) {
            prop_assert!(!t.term.is_empty());
            prop_assert!(t.term.len() <= MAX_TERM_BYTES);
            prop_assert!(t.start < t.end && t.end <= norm.len());
            prop_assert!(norm.is_char_boundary(t.start) && norm.is_char_boundary(t.end));
            prop_assert!(!t.term.chars().any(char::is_whitespace));
            // Terms are already in folded normal form.
            prop_assert_eq!(fold(&t.term), t.term.clone());
        }
    }

    #[test]
    fn case_does_not_change_terms_except_rarity(s in "[a-zA-Z ]{0,40}") {
        // Without camelCase boundaries to lose, upper-casing the whole input
        // folds to the same words.
        let lower = s.to_lowercase();
        let a: Vec<String> = tokenize_document(&lower).into_iter().map(|t| t.term).collect();
        let b: Vec<String> = tokenize_document(&lower.to_uppercase()).into_iter().map(|t| t.term).collect();
        prop_assert_eq!(a, b);
    }

    #[test]
    fn bloom_has_no_false_negatives(
        terms in proptest::collection::vec(".{0,20}", 0..40),
        key in proptest::collection::vec(any::<u8>(), 0..100),
        fpr in 0.001f64..0.3,
    ) {
        let mut b = Bloom::with_capacity(terms.len(), fpr);
        for t in &terms { b.insert(&key, t); }
        let bytes = b.to_bytes();
        let back = Bloom::from_bytes(&bytes).unwrap();
        prop_assert_eq!(back.to_bytes(), bytes.clone());
        for t in &terms {
            prop_assert!(b.contains(&key, t));
            prop_assert_eq!(Bloom::contains_serialized(&bytes, &key, t), Ok(true));
        }
    }

    #[test]
    fn bloom_parser_never_panics(bytes in proptest::collection::vec(any::<u8>(), 0..64)) {
        let _ = Bloom::from_bytes(&bytes);
        let _ = Bloom::contains_serialized(&bytes, b"k", "t");
    }
}

#[test]
fn arbitrary_bytes_as_utf8() {
    // Every invalid-UTF-8 byte string, lossily decoded, is still tokenised.
    let mut state = 0x1234_5678_9abc_def0u64;
    for _ in 0..2000 {
        let mut bytes = Vec::new();
        for _ in 0..48 {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            bytes.push((state >> 33) as u8);
        }
        let s = String::from_utf8_lossy(&bytes).into_owned();
        let _ = tokenize_document(&s);
    }
}
