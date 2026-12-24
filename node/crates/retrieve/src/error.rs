/// Errors that fail a whole request. A lane that fails or overruns does not
/// produce one of these: it is reported in [`crate::LaneReport`] and the
/// request continues without it.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The request breaks the contract (empty question, `k` out of range).
    #[error("invalid request: {0}")]
    Invalid(String),
    /// The index failed outside any lane (opening a reader for the read
    /// phase, for example).
    #[error("index: {0}")]
    Index(#[from] index::Error),
}

/// Result alias for this crate.
pub type Result<T> = std::result::Result<T, Error>;
