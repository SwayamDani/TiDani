//! The shared tokeniser (`swarm-tokenizer`) behind the index's
//! [`index::Tokenizer`] seam.
//!
//! The index never tokenises for itself; this adapter is what a node opens
//! its index with, so the keyword index, the exact lane, passage selection
//! and the routing Bloom filter all see the same terms.

use swarm_tokenizer::{term_hash64, tokenize_document, TOKENIZER_VERSION};

/// [`index::Tokenizer`] over `swarm-tokenizer`.
#[derive(Debug, Clone)]
pub struct SharedTokenizer {
    version: String,
}

impl Default for SharedTokenizer {
    fn default() -> Self {
        SharedTokenizer { version: format!("swarm-tokenizer/{TOKENIZER_VERSION}") }
    }
}

impl index::Tokenizer for SharedTokenizer {
    fn version(&self) -> &str {
        &self.version
    }

    fn tokenize(&self, text: &str, sink: &mut dyn FnMut(&str)) {
        for t in tokenize_document(text) {
            sink(&t.term);
        }
    }

    fn term_hash(&self, term: &str) -> u64 {
        term_hash64(term)
    }
}
