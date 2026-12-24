//! Ingestion for the node (RFC 0002 §3.5, §5.1, §7): the document model,
//! the structure-first chunker, admission control and read-time passage
//! selection.
//!
//! Not here yet: the watcher, reconciliation driver, converters (PDF,
//! Office, HTML) and the resource governor (crate `governor`). Code files
//! get a line-based fallback until the tree-sitter `code` crate exists; see
//! [`document::code`].
//!
//! ```
//! use ingest::{chunker::{Chunker, ChunkerConfig}, document::{self, Format}, tokens::HeuristicCounter};
//! let text = "# Title\n\nSome text. More text.\n";
//! let counter = HeuristicCounter::default();
//! let chunker = Chunker::new(ChunkerConfig::default(), &counter).unwrap();
//! for chunk in chunker.chunks(text, document::parse(text, &Format::Markdown)) {
//!     let chunk = chunk.unwrap();
//!     assert_eq!(chunk.text(text), &text[chunk.start..chunk.end]);
//! }
//! ```

pub mod admission;
pub mod chunker;
pub mod class;
pub mod document;
mod error;
pub mod passage;
pub mod segment;
pub mod tokens;

pub use class::FileClass;
pub use error::{Error, Result};
