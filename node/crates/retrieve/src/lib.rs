//! The node's retrieval contract (RFC 0002 §7) over the index store.
//!
//! A [`Retriever`] runs up to three lanes against one [`index::Index`]:
//!
//! - **keyword**: BM25 over the keyword index (term frequency 1, §3.2);
//! - **dense**: the question embedded at full precision and scored against
//!   the sign-bit codes (§3.3);
//! - **exact**: identifier-like question terms and quoted phrases, matched
//!   exactly (phrases verified against the chunk text).
//!
//! It fuses them ([`fusion`]), places exact matches so that no dense-only
//! or keyword-weaker hit outranks them, scores every candidate with a calibrated
//! relevance model ([`floor`]) and refuses with `no_match` when nothing
//! clears the floor. Results are read through [`index::Reader::read_chunk`],
//! so text that no longer matches the index is never served, and cut to the
//! passage that answers the question ([`ingest::passage`]). Lanes run under
//! a deadline; a lane that overruns is dropped and reported.
//!
//! [`Retriever::probe`] answers the router's question "how good is your best
//! hit?" with a confidence summary and no content-derived text.
//!
//! See README.md for the design, the reasons behind the defaults and
//! what is not verified.

pub mod embedder;
mod error;
mod exact;
pub mod floor;
pub mod fusion;
mod lanes;
pub mod query;
mod retriever;
pub mod tokenizer;
pub mod types;

pub use embedder::QueryEmbedder;
pub use error::{Error, Result};
pub use floor::{Calibration, Features, FloorModel, MatchState, Topic, TopicFeatures, Weights};
pub use fusion::{Candidate, ExactKind, ExactPolicy, Fusion, LaneHit};
pub use retriever::{Config, Depths, Ranked, Retriever, Scored, DEFAULT_FUSION};
pub use tokenizer::SharedTokenizer;
pub use types::*;
