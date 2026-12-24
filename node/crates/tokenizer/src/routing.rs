//! What the node and the cloud router must compute identically for the routing
//! Bloom filters (RFC 0002 section 9.3): the per-band, per-filter key, the
//! terms a question is gated on, and the entries a file name contributes.
//!
//! **Keys.** The workspace has one routing key (32 random bytes, named by a
//! key id; the cloud sends it to its nodes in the `routing_key` frame). Each
//! filter is keyed separately:
//!
//! ```text
//! filter_key = HMAC-SHA-256(routing_key,
//!                           "swarm-routing-filter/v1" 0x00 kind 0x00 lo 0x00 hi)
//! ```
//!
//! where `kind` is `terms` or `names` and `lo`, `hi` are the band's canonical
//! clearance labels as the `node_profile` frame carries them. A term is then
//! inserted as [`keyed_hash`](crate::keyed_hash)`(filter_key, term)`. So a term
//! and a file name that are spelled alike set different bits, and one band's
//! filter says nothing about another's. Whoever holds the routing key can
//! still test any word against any filter: the key protects the filters from
//! an outsider who obtains a profile, not from the key holder.
//!
//! **Gate terms.** Both sides use [`is_gate_term`] on the folded term: the
//! node cannot use the capitals signal of [`is_identifier_like`], because the
//! keyword index keeps folded terms only. So `getUserById` is not a gate term
//! (folded, `getuserbyid` is letters only) unless it is 20 characters or more,
//! while `get_user_by_id`, `INV-2029-00418` and `report.pdf` are.

use hmac::{Hmac, Mac};
use sha2::Sha256;

use crate::classify::is_identifier_like;
use crate::tokenize::{fold, normalize, tokenize_document, tokenize_query};

/// Length of the workspace routing key in bytes.
pub const ROUTING_KEY_LEN: usize = 32;

/// Longest gate term in UTF-8 bytes: the node's keyword index holds no longer
/// term, so a longer one could never be found in any filter.
pub const MAX_GATE_TERM_BYTES: usize = 64;

/// Domain-separation label of the filter-key derivation.
pub const FILTER_KEY_LABEL: &str = "swarm-routing-filter/v1";

/// The two filters of a band.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum FilterKind {
    /// Identifier-like terms of the band's chunks.
    Terms,
    /// Names of the files whose lowest chunk is in the band.
    Names,
}

impl FilterKind {
    /// `terms` or `names`, as hashed into the key.
    pub fn as_str(self) -> &'static str {
        match self {
            FilterKind::Terms => "terms",
            FilterKind::Names => "names",
        }
    }

    /// Parses [`FilterKind::as_str`].
    pub fn parse(s: &str) -> Option<FilterKind> {
        match s {
            "terms" => Some(FilterKind::Terms),
            "names" => Some(FilterKind::Names),
            _ => None,
        }
    }
}

/// The key of one band's filter (module docs). Any routing-key length is
/// accepted, as HMAC accepts any; the contract fixes it at
/// [`ROUTING_KEY_LEN`].
pub fn filter_key(routing_key: &[u8], kind: FilterKind, lo: &str, hi: &str) -> [u8; 32] {
    let mut out = [0u8; 32];
    if let Ok(mut mac) = Hmac::<Sha256>::new_from_slice(routing_key) {
        mac.update(FILTER_KEY_LABEL.as_bytes());
        mac.update(&[0]);
        mac.update(kind.as_str().as_bytes());
        mac.update(&[0]);
        mac.update(lo.as_bytes());
        mac.update(&[0]);
        mac.update(hi.as_bytes());
        out.copy_from_slice(&mac.finalize().into_bytes());
    }
    out
}

/// Whether a (folded) term takes part in the routing filters: identifier-like
/// and at most [`MAX_GATE_TERM_BYTES`] long.
pub fn is_gate_term(term: &str) -> bool {
    !term.is_empty() && term.len() <= MAX_GATE_TERM_BYTES && is_identifier_like(term)
}

/// The gate terms of a question: its query terms (each once, in order) that
/// pass [`is_gate_term`]. The router tests these against the filters.
pub fn gate_terms(question: &str) -> Vec<String> {
    tokenize_query(question).into_iter().map(|t| t.term).filter(|t| is_gate_term(t)).collect()
}

/// What a file name contributes to a names filter, each once, in order: the
/// whole base name normalised and folded (if it is at most
/// [`MAX_GATE_TERM_BYTES`] and not empty), then the gate terms of its tokens.
/// `name` is the base name (no directories).
pub fn name_entries(name: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let whole = fold(&normalize(name));
    if !whole.is_empty() && whole.len() <= MAX_GATE_TERM_BYTES {
        out.push(whole);
    }
    for t in tokenize_document(name) {
        if is_gate_term(&t.term) && !out.contains(&t.term) {
            out.push(t.term);
        }
    }
    out
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn keys_differ_by_kind_and_band() {
        let k = [7u8; 32];
        let a = filter_key(&k, FilterKind::Terms, "A", "Z");
        assert_ne!(a, filter_key(&k, FilterKind::Names, "A", "Z"));
        assert_ne!(a, filter_key(&k, FilterKind::Terms, "AA", "AZ"));
        assert_ne!(a, filter_key(&[8u8; 32], FilterKind::Terms, "A", "Z"));
        // The separators make ("A", "BZ") and ("AB", "Z") different.
        assert_ne!(filter_key(&k, FilterKind::Terms, "A", "BZ"), filter_key(&k, FilterKind::Terms, "AB", "Z"));
    }

    #[test]
    fn gate_terms_are_folded_identifiers() {
        assert_eq!(
            gate_terms("Which customer was invoice INV-2030-00417 issued to?"),
            vec!["inv-2030-00417".to_string()]
        );
        assert_eq!(gate_terms("verify_quokka_token"), vec!["verify_quokka_token".to_string()]);
        // Capitals are not a signal on folded terms.
        assert!(gate_terms("flushNumbatCache").is_empty());
        assert!(gate_terms("When was the launch moved?").is_empty());
    }

    #[test]
    fn name_entries_whole_and_parts() {
        let e = name_entries("Budget_2024 Q3.xlsx");
        assert_eq!(e.first().unwrap(), "budget_2024 q3.xlsx");
        assert!(e.contains(&"budget_2024".to_string()));
        assert!(e.contains(&"q3.xlsx".to_string()));
        assert!(!e.contains(&"xlsx".to_string()));
        assert_eq!(name_entries("Makefile"), vec!["makefile".to_string()]);
    }
}
