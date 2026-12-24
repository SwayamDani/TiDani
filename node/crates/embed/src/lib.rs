//! Embedding runtime for the node (RFC 0002 §6, phase 2): the model's own
//! tokenizer, an ONNX Runtime session, pooling, normalisation and the vector
//! quantisation the index stores (§3.3).
//!
//! The model is a directory produced at build time (`scripts/build-model.sh`)
//! and described by its `manifest.json`: which files, their SHA-256, and how
//! the model is used (pooling, prefixes, maximum tokens). Nothing is fetched
//! at run time. See README.md for the design notes.
//!
//! ```no_run
//! use embed::{Embedder, Options, Variant, sign_bits};
//! let mut opts = Options::new(2); // two intra-op threads, from the governor
//! opts.variant = Variant::Int8;
//! let e = Embedder::load("models/bge-small-en-v1.5", opts)?;
//! let docs = e.embed_documents(&["The budget grew by four percent."])?;
//! let q = e.embed_query("how much did the budget grow")?;
//! let code = sign_bits(&docs[0]); // 48 bytes at 384 dimensions
//! println!("{} -> {} bytes, identity {}", q.len(), code.len(), e.identity());
//! # Ok::<(), embed::Error>(())
//! ```

pub mod embedder;
pub mod error;
pub mod model;
pub mod quant;

pub use embedder::{BatchStats, Embedder, Options};
pub use error::{Error, Result};
pub use model::{
    file_entry, sha256_file, FileEntry, Manifest, ModelDescriptor, ModelIdentity, Pooling, ReducerEntry, Variant,
    MANIFEST_FILE, MANIFEST_FORMAT,
};
pub use quant::{
    asymmetric_score, cosine_f32_i8, hamming, quantize_i8, sign_bits, sign_bits_384, sign_bits_into, sign_code_len,
    Reducer, SeededProjection,
};
