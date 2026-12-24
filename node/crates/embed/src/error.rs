//! Error type.

use std::path::PathBuf;
use thiserror::Error;

/// Everything that can go wrong loading a model or embedding text.
#[derive(Debug, Error)]
pub enum Error {
    /// Reading a file of the model directory failed.
    #[error("io on {path}: {source}")]
    Io {
        /// The file.
        path: PathBuf,
        /// The cause.
        source: std::io::Error,
    },

    /// `manifest.json` is missing a field, has the wrong format version, or
    /// describes something this build cannot run.
    #[error("model manifest {path}: {msg}")]
    Manifest {
        /// The manifest file.
        path: PathBuf,
        /// What is wrong.
        msg: String,
    },

    /// A model file's SHA-256 is not the one recorded in the manifest. The
    /// file was replaced or corrupted; vectors from it would not be in the
    /// index's embedding space.
    #[error("{path}: sha256 is {found}, manifest says {expected}")]
    HashMismatch {
        /// The file.
        path: PathBuf,
        /// Hash in the manifest.
        expected: String,
        /// Hash of the file on disk.
        found: String,
    },

    /// The tokenizer failed to load or to encode.
    #[error("tokenizer: {0}")]
    Tokenizer(String),

    /// ONNX Runtime failed to build the session or to run it.
    #[error("onnx runtime: {0}")]
    Runtime(String),

    /// The model's inputs or outputs are not what an encoder must have.
    #[error("model graph: {0}")]
    Graph(String),

    /// A caller broke a documented precondition.
    #[error("invalid input: {0}")]
    Invalid(String),
}

/// Result alias.
pub type Result<T, E = Error> = std::result::Result<T, E>;

impl Error {
    pub(crate) fn io(path: impl Into<PathBuf>, source: std::io::Error) -> Self {
        Error::Io { path: path.into(), source }
    }

    pub(crate) fn manifest(path: impl Into<PathBuf>, msg: impl Into<String>) -> Self {
        Error::Manifest { path: path.into(), msg: msg.into() }
    }
}

impl<R> From<ort::Error<R>> for Error {
    fn from(e: ort::Error<R>) -> Self {
        Error::Runtime(e.to_string())
    }
}
