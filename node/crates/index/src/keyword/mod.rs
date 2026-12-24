//! The keyword index, behind a trait (RFC 0002 §3.2).
//!
//! The store hands the keyword index a document id (a `texts.text_id`) and its
//! terms inside the file's write transaction, and asks it for ranked document
//! ids at query time. Everything else (which chunks a text belongs to, levels,
//! deduplication, lengths) stays in the store, so an implementation only has to
//! be an inverted index.
//!
//! [`Fts5Keyword`] is the shipped implementation. A Tantivy prototype lives in
//! the benchmark binary; see the README for why it is not used.

pub mod fts5;
pub mod fts_tokenizer;
pub mod stop;

pub use fts5::Fts5Keyword;
pub use fts_tokenizer::register as register_tokenizer;

use crate::error::Result;
use rusqlite::Connection;

/// One term of a query, already normalised by the shared tokenizer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryTerm {
    pub term: String,
    /// Match every term that starts with `term`.
    pub prefix: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatchMode {
    /// Documents containing at least one term, ranked (the normal search).
    Any,
    /// Documents containing every term (phrase candidates, keyword mode).
    All,
}

/// A ranked document and the chunk the caller is allowed to see it through.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScoredDoc {
    pub doc: i64,
    pub chunk_id: i64,
    pub score: f64,
}

/// What a keyword index may ask the store while ranking.
pub trait ScoringContext {
    /// Number of documents and their total length in terms.
    fn collection(&mut self) -> Result<(u64, u64)>;
    /// Length in terms of one document.
    fn doc_len(&mut self, doc: i64) -> Result<u32>;
    /// The chunk through which the caller may see `doc`, or `None` if every
    /// chunk with this text is above the caller's level. Called only for
    /// documents that would enter the result, so filtering happens inside the
    /// ranking and never shortens the list after the fact.
    fn visible(&mut self, doc: i64) -> Result<Option<i64>>;
}

/// How much compaction work to do now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Compaction {
    /// Bounded incremental work (about `pages` pages written); cheap enough to
    /// run between files under the governor.
    Step { pages: u32 },
    /// Rewrite the index into its smallest form. Cost grows with index size.
    Full,
}

/// An inverted index of documents (texts) to terms.
///
/// Writes take the SQLite connection that holds the file's open transaction.
/// An implementation that keeps its data elsewhere cannot join that
/// transaction; `after_commit` and `after_rollback` are its only signal.
pub trait KeywordIndex: Send + Sync {
    /// Short name stored in `meta.keyword_backend`.
    fn backend(&self) -> &'static str;
    /// Prefix of the SQLite tables this index owns (for size reports).
    fn table_prefix(&self) -> &'static str;
    /// Per-connection setup (custom tokenizers, functions).
    fn prepare_connection(&self, conn: &Connection) -> Result<()>;
    /// Creates the index's tables in a new database.
    fn create(&self, conn: &Connection) -> Result<()>;

    fn insert(&self, tx: &Connection, doc: i64, terms: &[&str]) -> Result<()>;
    fn delete(&self, tx: &Connection, doc: i64) -> Result<()>;
    fn after_commit(&self) -> Result<()> {
        Ok(())
    }
    fn after_rollback(&self) {}

    /// Top `limit` visible documents by BM25.
    fn search(
        &self,
        conn: &Connection,
        terms: &[QueryTerm],
        mode: MatchMode,
        limit: usize,
        ctx: &mut dyn ScoringContext,
    ) -> Result<Vec<ScoredDoc>>;

    /// Number of documents containing `term` (exact, deletions included).
    fn doc_frequency(&self, conn: &Connection, term: &QueryTerm) -> Result<u64>;

    /// Calls `f` with each document containing `term`, in ascending order,
    /// until it returns `false`.
    fn postings(&self, conn: &Connection, term: &str, f: &mut dyn FnMut(i64) -> Result<bool>) -> Result<()>;

    /// Up to `limit` (term, document frequency) pairs with `term > after`,
    /// in term order.
    fn vocabulary(&self, conn: &Connection, after: &str, limit: usize) -> Result<Vec<(String, u64)>>;

    fn compact(&self, conn: &Connection, how: Compaction) -> Result<()>;
}
