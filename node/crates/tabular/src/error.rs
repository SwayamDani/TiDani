//! Errors.

/// Anything that can go wrong in this crate, except a refused query (see [`crate::sql::QueryError`]).
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// File system error.
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    /// The file could not be parsed.
    #[error("read: {0}")]
    Read(String),
    /// The file is over a memory ceiling and was not read.
    #[error("too large: {0}")]
    TooLarge(String),
    /// The file's extension is not a tabular format.
    #[error("unsupported format: {0}")]
    Unsupported(String),
    /// DuckDB error.
    #[error("duckdb: {0}")]
    Db(#[from] duckdb::Error),
    /// Registry (SQLite) error.
    #[error("registry: {0}")]
    Registry(#[from] rusqlite::Error),
    /// Stored metadata could not be decoded.
    #[error("metadata: {0}")]
    Meta(String),
    /// The store's files and the key given do not agree.
    #[error("store key: {0}")]
    Key(KeyProblem),
}

/// Why a store could not be opened with the key (or lack of one) given. The
/// messages are fixed text: never the key, never a statement that held it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum KeyProblem {
    /// The store is encrypted and no key was given.
    #[error("the store is encrypted and no key was given")]
    KeyRequired,
    /// The key does not open the store.
    #[error("the key does not open the store")]
    WrongKey,
    /// A key was given but the store is not encrypted.
    #[error("the store is not encrypted, but a key was given")]
    NotEncrypted,
}

/// Result alias.
pub type Result<T> = std::result::Result<T, Error>;
