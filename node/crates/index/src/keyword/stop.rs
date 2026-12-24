//! Terms the keyword index does not store (RFC 0002 §3.2, E1 of the
//! after-measurement plan).
//!
//! English function words sit in most chunks, so each costs a posting per
//! chunk (about one byte after delta coding) while carrying almost no
//! ranking weight: with every term counted once per chunk, BM25's idf for a
//! term in more than half the chunks is below 0.7 against 6 to 10 for a
//! content word. See the crate README, "Pruning very common terms".
//!
//! The list is fixed, not learnt from the node's own text, so an index built
//! on Monday and one built on Friday agree, and a term's presence never
//! depends on what was indexed before it. Changing the list changes
//! [`Fts5Keyword::backend`](super::Fts5Keyword), which makes existing indexes
//! incompatible, so they are rebuilt.
//!
//! Document length still counts these words (the store keeps `texts.len`
//! from the tokeniser's full output), so length normalisation is unchanged.

/// Sorted, lower-case; the tokeniser has already case-folded.
const STOP_TERMS: &[&str] = &[
    "a", "about", "after", "all", "also", "am", "an", "and", "any", "are", "as", "at", "be", "been", "but", "by",
    "can", "did", "do", "does", "for", "from", "had", "has", "have", "he", "her", "his", "if", "in", "into", "is",
    "it", "its", "of", "on", "or", "our", "she", "so", "such", "than", "that", "the", "their", "them", "then", "there",
    "these", "they", "this", "to", "was", "we", "were", "which", "who", "will", "with", "would", "you", "your",
];

/// Is `term` too common to be worth a posting list?
pub fn is_stop_term(term: &str) -> bool {
    STOP_TERMS.binary_search(&term).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_is_sorted_and_unique() {
        assert!(STOP_TERMS.windows(2).all(|w| w[0] < w[1]));
    }

    #[test]
    fn content_words_are_kept() {
        assert!(is_stop_term("the"));
        assert!(!is_stop_term("patient"));
        assert!(!is_stop_term("theory"));
    }
}
