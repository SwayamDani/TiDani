//! Thin WebAssembly binding layer (feature `wasm`). Exposes only what the
//! cloud router needs: no document tokenising, no Bloom building.

// wasm-bindgen's generated glue uses unsafe; the rest of the crate denies it.
#![allow(unsafe_code)]
// The generated glue is not documented.
#![allow(missing_docs)]

use wasm_bindgen::prelude::*;

/// [`crate::TOKENIZER_VERSION`].
#[wasm_bindgen]
pub fn tokenizer_version() -> u32 {
    crate::TOKENIZER_VERSION
}

/// Terms of a query, each once, in order.
#[wasm_bindgen]
pub fn tokenize_query(text: &str) -> Vec<String> {
    crate::tokenize_query(text).into_iter().map(|t| t.term).collect()
}

/// The identifier-like terms of a query, each once, in order.
#[wasm_bindgen]
pub fn rare_query_terms(text: &str) -> Vec<String> {
    crate::tokenize_query(text).into_iter().filter(|t| t.rare).map(|t| t.term).collect()
}

/// [`crate::is_identifier_like`].
#[wasm_bindgen]
pub fn classify_term(term: &str) -> bool {
    crate::is_identifier_like(term)
}

/// [`crate::keyed_hash`]: 16 bytes.
#[wasm_bindgen]
pub fn keyed_hash(key: &[u8], term: &str) -> Vec<u8> {
    crate::keyed_hash(key, term).to_vec()
}

/// [`crate::term_hash64`] (a BigInt in JavaScript).
#[wasm_bindgen]
pub fn stable_hash64(term: &str) -> u64 {
    crate::term_hash64(term)
}

/// Whether a serialised filter contains a term (hashed with `key`). Throws if
/// the filter is malformed.
#[wasm_bindgen]
pub fn bloom_contains(filter: &[u8], key: &[u8], term: &str) -> Result<bool, JsError> {
    crate::Bloom::contains_serialized(filter, key, term).map_err(|e| JsError::new(&e.to_string()))
}

/// [`crate::filter_key`]: the 32-byte key of one band's filter. `kind` is
/// `terms` or `names`; throws on anything else.
#[wasm_bindgen]
pub fn routing_filter_key(routing_key: &[u8], kind: &str, lo: &str, hi: &str) -> Result<Vec<u8>, JsError> {
    let kind = crate::FilterKind::parse(kind).ok_or_else(|| JsError::new("kind must be terms or names"))?;
    Ok(crate::filter_key(routing_key, kind, lo, hi).to_vec())
}

/// [`crate::gate_terms`]: the terms a question is gated on, each once, in order.
#[wasm_bindgen]
pub fn gate_terms(text: &str) -> Vec<String> {
    crate::gate_terms(text)
}

/// [`crate::name_entries`]: what a file name puts in a names filter.
#[wasm_bindgen]
pub fn name_entries(name: &str) -> Vec<String> {
    crate::name_entries(name)
}
