//! The model directory: descriptor, manifest, file hashes and identity
//! (RFC 0002 §6.2, §6.3).
//!
//! A model directory holds the ONNX inference files, `tokenizer.json`,
//! optional reducer data and `manifest.json`, which names every file with its
//! SHA-256 and describes how the model is used (pooling, prefixes, limits).
//! The directory is produced at build time by `scripts/build-model.sh`; at
//! run time nothing is fetched.

use crate::error::{Error, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fmt;
use std::io::Read;
use std::path::{Path, PathBuf};

/// Manifest format this build reads and writes.
pub const MANIFEST_FORMAT: u32 = 1;

/// The manifest's file name inside a model directory.
pub const MANIFEST_FILE: &str = "manifest.json";

/// How token vectors become one text vector.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Pooling {
    /// The first token's ([CLS]) vector. BGE models.
    Cls,
    /// Mean over the real (unmasked) tokens.
    Mean,
}

/// What defines a model's embedding space, apart from its weights. Every node
/// and the cloud's query embedder must agree on all of it (§6.2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelDescriptor {
    /// Upstream model id, e.g. `BAAI/bge-small-en-v1.5`.
    pub id: String,
    /// Upstream revision (the Hugging Face commit the export was made from).
    pub revision: String,
    /// Output dimension.
    pub dims: usize,
    /// Maximum sequence length in tokens, special tokens included. Longer
    /// input is truncated.
    pub max_tokens: usize,
    /// Text prepended to a question before embedding. Empty for the current
    /// aligner, which embeds questions and passages the same way.
    #[serde(default)]
    pub query_prefix: String,
    /// Text prepended to a passage before embedding.
    #[serde(default)]
    pub document_prefix: String,
    /// Pooling.
    pub pooling: Pooling,
    /// L2-normalise the pooled vector.
    pub normalize: bool,
}

impl ModelDescriptor {
    /// `BAAI/bge-small-en-v1.5` exactly as the Python aligner uses it today:
    /// sentence-transformers modules Transformer → Pooling(cls) → Normalize,
    /// `max_seq_length` 512, and no query instruction (the aligner calls
    /// `encode` on questions and passages alike).
    pub fn bge_small_en_v1_5() -> Self {
        ModelDescriptor {
            id: "BAAI/bge-small-en-v1.5".into(),
            revision: "5c38ec7c405ec4b44b94cc5a9bb96e735b38267a".into(),
            dims: 384,
            max_tokens: 512,
            query_prefix: String::new(),
            document_prefix: String::new(),
            pooling: Pooling::Cls,
            normalize: true,
        }
    }
}

/// Which inference file to run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Variant {
    /// The float32 export.
    Fp32,
    /// The same export with weights dynamically quantised to int8 (§6.1).
    Int8,
}

impl Variant {
    /// Name used in the manifest and in the identity string.
    pub fn as_str(self) -> &'static str {
        match self {
            Variant::Fp32 => "fp32",
            Variant::Int8 => "int8",
        }
    }
}

impl std::str::FromStr for Variant {
    type Err = Error;
    fn from_str(s: &str) -> Result<Self> {
        match s {
            "fp32" => Ok(Variant::Fp32),
            "int8" => Ok(Variant::Int8),
            _ => Err(Error::Invalid(format!("unknown variant {s:?} (fp32 or int8)"))),
        }
    }
}

/// A file of the model directory with its hash.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileEntry {
    /// Path relative to the model directory.
    pub file: String,
    /// Lower-case hex SHA-256 of the file.
    pub sha256: String,
    /// Size in bytes.
    pub bytes: u64,
}

/// A reducer's data file (see [`crate::quant::SeededProjection`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReducerEntry {
    /// Output dimension.
    pub dims: usize,
    /// The data file.
    #[serde(flatten)]
    pub file: FileEntry,
}

/// `manifest.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    /// [`MANIFEST_FORMAT`].
    pub format: u32,
    /// How the model is used.
    pub model: ModelDescriptor,
    /// `tokenizer.json`.
    pub tokenizer: FileEntry,
    /// Inference files by variant.
    pub variants: BTreeMap<Variant, FileEntry>,
    /// Reducers shipped with the model, by output dimension.
    #[serde(default)]
    pub reducers: Vec<ReducerEntry>,
    /// Free-form provenance (tool versions, quantiser settings). Not part of
    /// the identity.
    #[serde(default)]
    pub provenance: BTreeMap<String, String>,
}

impl Manifest {
    /// Reads `dir/manifest.json`.
    pub fn read(dir: &Path) -> Result<Self> {
        let path = dir.join(MANIFEST_FILE);
        let bytes = std::fs::read(&path).map_err(|e| Error::io(&path, e))?;
        let m: Manifest = serde_json::from_slice(&bytes).map_err(|e| Error::manifest(&path, e.to_string()))?;
        if m.format != MANIFEST_FORMAT {
            return Err(Error::manifest(&path, format!("format {} (this build reads {MANIFEST_FORMAT})", m.format)));
        }
        if m.model.dims == 0 || !m.model.dims.is_multiple_of(8) {
            return Err(Error::manifest(&path, format!("dims {} must be a positive multiple of 8", m.model.dims)));
        }
        if m.model.max_tokens < 3 {
            return Err(Error::manifest(&path, "max_tokens below 3"));
        }
        for f in m.files() {
            if f.file.contains("..") || Path::new(&f.file).is_absolute() {
                return Err(Error::manifest(&path, format!("file {:?} escapes the model directory", f.file)));
            }
        }
        Ok(m)
    }

    /// Writes `dir/manifest.json`.
    pub fn write(&self, dir: &Path) -> Result<()> {
        let path = dir.join(MANIFEST_FILE);
        let mut json = serde_json::to_string_pretty(self).map_err(|e| Error::manifest(&path, e.to_string()))?;
        json.push('\n');
        std::fs::write(&path, json).map_err(|e| Error::io(&path, e))
    }

    /// Every file the manifest names.
    pub fn files(&self) -> impl Iterator<Item = &FileEntry> {
        std::iter::once(&self.tokenizer).chain(self.variants.values()).chain(self.reducers.iter().map(|r| &r.file))
    }

    /// The entry for `variant`.
    pub fn variant(&self, dir: &Path, variant: Variant) -> Result<&FileEntry> {
        self.variants
            .get(&variant)
            .ok_or_else(|| Error::manifest(dir.join(MANIFEST_FILE), format!("no {} variant", variant.as_str())))
    }

    /// The identity of `variant` (see [`ModelIdentity`]).
    pub fn identity(&self, dir: &Path, variant: Variant) -> Result<ModelIdentity> {
        let entry = self.variant(dir, variant)?;
        // The config digest covers everything besides the weights that
        // changes a vector: the descriptor (pooling, prefixes, max tokens,
        // normalisation) and the tokenizer file.
        let mut h = Sha256::new();
        h.update(serde_json::to_vec(&self.model).map_err(|e| Error::manifest(dir.join(MANIFEST_FILE), e.to_string()))?);
        h.update(b"\0");
        h.update(self.tokenizer.sha256.as_bytes());
        let config = hex(&h.finalize())[..16].to_string();
        Ok(ModelIdentity {
            id: self.model.id.clone(),
            revision: self.model.revision.clone(),
            variant,
            dims: self.model.dims,
            model_sha256: entry.sha256.clone(),
            config,
        })
    }
}

/// What the index stores to know which embedding space its vectors are in
/// (§6.3). Two embedders produce comparable vectors only if their identities
/// are equal.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ModelIdentity {
    /// Upstream model id.
    pub id: String,
    /// Upstream revision.
    pub revision: String,
    /// Inference variant.
    pub variant: Variant,
    /// Output dimension.
    pub dims: usize,
    /// SHA-256 of the inference file.
    pub model_sha256: String,
    /// First 16 hex digits of SHA-256 over the descriptor and the tokenizer
    /// file's hash.
    pub config: String,
}

impl ModelIdentity {
    /// The part after the model id, for the index's `model_rev` meta key:
    /// `<revision>/<variant>/sha256:<model file hash>/cfg:<config digest>`.
    pub fn rev_string(&self) -> String {
        format!("{}/{}/sha256:{}/cfg:{}", self.revision, self.variant.as_str(), self.model_sha256, self.config)
    }
}

impl fmt::Display for ModelIdentity {
    /// `<id>@<rev_string>`, stable across processes and platforms.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}@{}", self.id, self.rev_string())
    }
}

/// Lower-case hex SHA-256 of a file, streamed.
pub fn sha256_file(path: &Path) -> Result<String> {
    let mut f = std::fs::File::open(path).map_err(|e| Error::io(path, e))?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf).map_err(|e| Error::io(path, e))?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(hex(&h.finalize()))
}

/// Builds a [`FileEntry`] for `dir/file`.
pub fn file_entry(dir: &Path, file: &str) -> Result<FileEntry> {
    let path = dir.join(file);
    let bytes = std::fs::metadata(&path).map_err(|e| Error::io(&path, e))?.len();
    Ok(FileEntry { file: file.to_string(), sha256: sha256_file(&path)?, bytes })
}

/// Checks that `dir/entry.file` hashes to `entry.sha256`; returns its path.
pub(crate) fn verified_path(dir: &Path, entry: &FileEntry, verify: bool) -> Result<PathBuf> {
    let path = dir.join(&entry.file);
    if verify {
        let found = sha256_file(&path)?;
        if !found.eq_ignore_ascii_case(&entry.sha256) {
            return Err(Error::HashMismatch { path, expected: entry.sha256.clone(), found });
        }
    }
    Ok(path)
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(s, "{b:02x}");
    }
    s
}
