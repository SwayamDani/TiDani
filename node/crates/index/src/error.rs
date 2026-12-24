use thiserror::Error;

#[derive(Debug, Error)]
pub enum Error {
    #[error("sqlite: {0}")]
    Sqlite(#[from] rusqlite::Error),

    #[error("io: {0}")]
    Io(#[from] std::io::Error),

    /// The database was built under a different format, tokenizer or keyword
    /// backend. The index is derived data (RFC 0002 §2.4): build a new one
    /// beside it and swap; there is no in-place migration.
    #[error("index at {path} is incompatible: {what} is {found:?}, this build expects {expected:?}")]
    Incompatible { path: String, what: &'static str, found: String, expected: String },

    /// A caller broke a documented precondition (unsorted listing, bad range…).
    #[error("invalid input: {0}")]
    Invalid(String),

    #[error("no such {0}")]
    NotFound(&'static str),

    /// A chunk introduces a text the index does not hold yet, and the file
    /// carries no vector for it ([`crate::Index::chunks_needing_vectors`]).
    #[error("chunk {chunk} needs a vector: its text is new to the index")]
    MissingVector { chunk: usize },

    /// The vector files disagree with the database (missing, damaged or in
    /// use by another `Index`). The index is derived data: rebuild it.
    #[error("vector store: {0}")]
    VectorStore(String),
}

pub type Result<T, E = Error> = std::result::Result<T, E>;
