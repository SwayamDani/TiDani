//! Asserts the implementation against tests/vectors.json, the contract shared
//! with the WebAssembly test.
#![allow(missing_docs, clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use serde_json::Value;
use swarm_tokenizer::*;

fn vectors() -> Value {
    serde_json::from_str(include_str!("vectors.json")).unwrap()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len() / 2).map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap()).collect()
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array().unwrap().iter().map(|s| s.as_str().unwrap().to_owned()).collect()
}

#[test]
fn version_matches_vectors() {
    assert_eq!(vectors()["tokenizer_version"].as_u64().unwrap(), u64::from(TOKENIZER_VERSION));
}

#[test]
fn document_tokenisation() {
    let v = vectors();
    let cases = v["tokenize"].as_array().unwrap();
    assert!(cases.len() >= 250);
    for c in cases {
        let input = c["input"].as_str().unwrap();
        let toks = tokenize_document(input);
        let terms: Vec<String> = toks.iter().map(|t| t.term.clone()).collect();
        let rare: Vec<String> = toks.iter().filter(|t| t.rare).map(|t| t.term.clone()).collect();
        assert_eq!(terms, strings(&c["terms"]), "terms for {input:?}");
        assert_eq!(rare, strings(&c["rare"]), "rare for {input:?}");
    }
}

#[test]
fn query_tokenisation() {
    let v = vectors();
    for c in v["tokenize"].as_array().unwrap() {
        let input = c["input"].as_str().unwrap();
        let toks = tokenize_query(input);
        let terms: Vec<String> = toks.iter().map(|t| t.term.clone()).collect();
        let rare: Vec<String> = toks.iter().filter(|t| t.rare).map(|t| t.term.clone()).collect();
        assert_eq!(terms, strings(&c["query_terms"]), "query terms for {input:?}");
        assert_eq!(rare, strings(&c["query_rare"]), "query rare for {input:?}");
    }
}

#[test]
fn classifier() {
    let v = vectors();
    let cases = v["classify"].as_array().unwrap();
    assert!(cases.len() >= 60);
    for c in cases {
        let term = c["term"].as_str().unwrap();
        assert_eq!(is_identifier_like(term), c["rare"].as_bool().unwrap(), "classify {term:?}");
    }
}

#[test]
fn stable_hash() {
    let v = vectors();
    for c in v["stable_hash64"].as_array().unwrap() {
        let input = c["input"].as_str().unwrap();
        assert_eq!(format!("{:016x}", term_hash64(input)), c["hash"].as_str().unwrap(), "{input:?}");
    }
}

#[test]
fn keyed_hash_vectors() {
    let v = vectors();
    let cases = v["keyed_hash"].as_array().unwrap();
    assert!(cases.len() >= 40);
    for c in cases {
        let key = unhex(c["key_hex"].as_str().unwrap());
        let term = c["term"].as_str().unwrap();
        let expect = c["hash"].as_str().unwrap();
        assert_eq!(hex(&keyed_hash(&key, term)), expect, "{term:?}");
        assert_eq!(hex(&keyed_hash(&key, term))[..16], format!("{:016x}", keyed_hash64(&key, term)));
    }
}

#[test]
fn rfc4231_case_1_prefix() {
    // RFC 4231 test case 1: the full tag starts b0344c61d8db38535ca8afceaf0bf12b.
    assert_eq!(hex(&keyed_hash(&[0x0b; 20], "Hi There")), "b0344c61d8db38535ca8afceaf0bf12b");
}

#[test]
fn bloom_vectors() {
    let v = vectors();
    for c in v["bloom"].as_array().unwrap() {
        let name = c["name"].as_str().unwrap();
        let key = unhex(c["key_hex"].as_str().unwrap());
        let mut b = Bloom::with_params(c["bits"].as_u64().unwrap() as u32, c["hashes"].as_u64().unwrap() as u8);
        for t in strings(&c["inserted"]) {
            b.insert(&key, &t);
        }
        assert_eq!(hex(&b.to_bytes()), c["serialized_hex"].as_str().unwrap(), "serialised {name}");

        let parsed = Bloom::from_bytes(&unhex(c["serialized_hex"].as_str().unwrap())).unwrap();
        assert_eq!(parsed, b);
        for t in strings(&c["present"]) {
            assert!(parsed.contains(&key, &t), "{name}: {t:?}");
        }
        for t in strings(&c["absent"]) {
            assert!(!parsed.contains(&key, &t), "{name}: {t:?}");
        }
        let ser = unhex(c["serialized_hex"].as_str().unwrap());
        for t in strings(&c["present"]) {
            assert_eq!(Bloom::contains_serialized(&ser, &key, &t), Ok(true));
        }
        for t in strings(&c["absent"]) {
            assert_eq!(Bloom::contains_serialized(&ser, &key, &t), Ok(false));
        }
    }
}

#[test]
fn bloom_rejects_malformed() {
    let v = vectors();
    for c in v["bloom_invalid"].as_array().unwrap() {
        let bytes = unhex(c["hex"].as_str().unwrap());
        assert!(Bloom::from_bytes(&bytes).is_err(), "{}", c["name"]);
        assert!(Bloom::contains_serialized(&bytes, b"k", "t").is_err(), "{}", c["name"]);
    }
}

#[test]
fn bloom_sizing() {
    let v = vectors();
    for c in v["bloom_sizing"].as_array().unwrap() {
        let b = Bloom::with_capacity(c["terms"].as_u64().unwrap() as usize, c["fpr"].as_f64().unwrap());
        assert_eq!(u64::from(b.bit_count()), c["bits"].as_u64().unwrap(), "{c}");
        assert_eq!(u64::from(b.hash_count()), c["hashes"].as_u64().unwrap(), "{c}");
    }
}

#[test]
fn bloom_measured_false_positive_rate() {
    let key = b"fp-test-key";
    let n = 5000;
    let mut b = Bloom::with_capacity(n, 0.01);
    for i in 0..n {
        b.insert(key, &format!("member-{i}"));
    }
    for i in 0..n {
        assert!(b.contains(key, &format!("member-{i}")));
    }
    let fp = (0..20000).filter(|i| b.contains(key, &format!("outsider-{i}"))).count();
    let rate = fp as f64 / 20000.0;
    assert!(rate < 0.02, "false positive rate {rate}");
    // A different key sees an essentially unrelated filter.
    let other = (0..2000).filter(|i| b.contains(b"other-key", &format!("member-{i}"))).count();
    assert!(other < 100, "other key matched {other} of 2000");
}

#[test]
fn offsets_point_into_the_normalised_text() {
    let text = "Call getUserById(42) now \u{ff21}\u{ff22} 東京タワー";
    let norm = normalize(text);
    for t in tokenize_document(text) {
        let src = &norm[t.start..t.end];
        assert!(!src.is_empty());
        // The term is the fold of its source text, apart from the cases
        // where the rules rewrite it (apostrophes, grouped numbers).
        assert_eq!(fold(src), t.term, "{src:?}");
    }
}
