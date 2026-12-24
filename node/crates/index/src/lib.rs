//! The node's index store (RFC 0002 §3, phase 1).
//!
//! One SQLite database holds the ledger of files, the chunks, the keyword
//! index, the stored text of converted documents and the routing tables, and
//! every change to a file happens in one transaction. See README.md for the
//! data model, the transaction rule and the measurements behind the choices.
//!
//! ```no_run
//! use index::*;
//! use std::sync::Arc;
//! let idx = Index::open("index.db", Arc::new(SimpleTokenizer), Options::default())?;
//! let src = idx.writer().source("/home/me/notes")?;
//! let text = "Quarterly budget review.\nThe budget grew by four percent.";
//! let update = FileUpdate {
//!     source_id: src,
//!     rel_path: "budget.md".into(),
//!     stat: FileStat { size: text.len() as u64, mtime_ns: 1 },
//!     content_hash: content_hash(text.as_bytes()),
//!     converter: "text".into(),
//!     converter_version: "1".into(),
//!     level: 0,
//!     store_text: false,
//!     chunks: vec![ChunkSpec { start: 0, end: text.len(), unit_kind: 0, unit_ref: None, level: 0, band: 0 }],
//! };
//! let prepared = idx.prepare(update, text)?;
//! idx.writer().index_file(&prepared)?;
//! let hits = idx.reader()?.keyword_search("budget", 0, 10)?;
//! # Ok::<(), index::Error>(())
//! ```

pub mod error;
mod hash;
pub mod hot;
pub mod keyword;
pub mod ledger;
pub mod read;
pub mod schema;
pub mod stats;
mod store;
pub mod term_band;
pub mod tokenize;
pub mod vectors;

pub mod write;

pub use error::{Error, Result};
pub use hash::{content_hash, ContentHash};
pub use keyword::{Compaction, Fts5Keyword, KeywordIndex, MatchMode, QueryTerm};
pub use ledger::{Change, FileId, FileRecord, LedgerCounts, Listed, ReconcileSummary, SourceId, Status};
pub use read::{stat_path, ChunkLocation, FsSource, KeywordHit, PhraseResult, ReadOutcome, SourceReader};
pub use stats::{ClassSize, SizeReport};
pub use store::{Index, Options, Reader, Writer};
pub use term_band::{BandLevels, BandRefresh};
pub use tokenize::{SimpleTokenizer, Tokenizer};
pub use vectors::{assign, BandSums, HotTier, Int8Tier, Recluster, VectorCodes, VectorConfig, VectorHit};
pub use write::{ChunkSpec, FileStat, FileUpdate, Outcome, PreparedFile, Tx};

/// Unkeyed 64-bit BLAKE3 prefix, for callers that need a stable hash of
/// bytes outside an index (benchmarks, sharding).
pub fn hash64(bytes: &[u8]) -> u64 {
    u64::from_le_bytes(blake3::hash(bytes).as_bytes()[..8].try_into().unwrap())
}
