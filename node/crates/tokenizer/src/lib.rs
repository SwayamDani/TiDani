//! Shared tokeniser, term hashing and Bloom filter for the Swarm aligner and
//! the cloud router (RFC 0002 sections 3.2, 9.3 and 14).
//!
//! The same source is built natively (the PC) and to WebAssembly (the cloud).
//! Its output is a contract: the cloud must turn a question into exactly the
//! terms the PC turned its documents into. Any change to the output of any
//! public function here, including a change caused by a dependency upgrade,
//! must bump [`TOKENIZER_VERSION`] and regenerate `tests/vectors.json`.
//!
//! No file, network, clock or randomness is used anywhere in this crate.

mod bloom;
mod classify;
mod hash;
mod routing;
mod tokenize;
#[cfg(feature = "wasm")]
mod wasm;

pub use bloom::{Bloom, BloomError, BLOOM_FORMAT_VERSION, BLOOM_HEADER_LEN};
pub use classify::is_identifier_like;
pub use hash::{keyed_hash, keyed_hash64, stable_hash64, term_hash64};
pub use routing::{
    filter_key, gate_terms, is_gate_term, name_entries, FilterKind, FILTER_KEY_LABEL, MAX_GATE_TERM_BYTES,
    ROUTING_KEY_LEN,
};
pub use tokenize::{fold, normalize, tokenize_document, tokenize_query, Token, MAX_TERM_BYTES};

/// Version of the tokeniser's behaviour. Written next to every Bloom filter
/// and sent in the relay frame so the router can ignore filters it cannot
/// read. Bump on ANY change in output of the functions in this crate.
pub const TOKENIZER_VERSION: u32 = 2;
