/// Errors from this crate.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The token counter failed (the model's tokenizer).
    #[error("token counter: {0}")]
    Counter(String),
    /// A configuration that cannot work, for example a budget above what the
    /// model can embed.
    #[error("invalid configuration: {0}")]
    Config(String),
    /// Reading a file or a `.gitignore` failed.
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
}

/// Result alias for this crate.
pub type Result<T> = std::result::Result<T, Error>;
