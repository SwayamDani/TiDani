//! The node's state: the stores, the model, the rules, the sources. One [`Node`] per process
//! (one `Index` per database, as the index crate requires).

use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};

use convert::isolate::WorkerCommand;
use embed::{Embedder, ModelIdentity, Variant};
use index::{Index, VectorConfig};
use ingest::admission::Admission;
use retrieve::{QueryEmbedder, Retriever};

use crate::levels::Rules;
use crate::paths::Home;
use crate::sources::Registry;
use crate::swarmignore::SwarmIgnore;

/// How to open a node.
#[derive(Debug, Clone)]
pub struct Config {
    /// The home directory.
    pub home: Home,
    /// The embedding model directory.
    pub model_dir: PathBuf,
    /// How to start a convert worker; `None` converts in this process (tests, no isolation).
    pub worker: Option<WorkerCommand>,
    /// Threads for the query embedder.
    pub query_threads: usize,
    /// Keep a tabular store (DuckDB).
    pub tabular: bool,
    /// The sources file (default: `sources.json` in the home).
    pub sources_file: Option<PathBuf>,
    /// The at-rest storage key (crate::keys). The binary always has one; `None` (tests only)
    /// leaves the stores in plaintext.
    pub key: Option<secrets::StoreKey>,
}

/// Everything a running node holds.
pub struct Node {
    /// Home directory.
    pub home: Home,
    /// Watch sources.
    pub registry: Registry,
    /// `.swarmignore`.
    pub ignore: SwarmIgnore,
    /// Classification rules.
    pub rules: Arc<Rules>,
    /// The index store.
    pub index: Index,
    /// The tabular store, if enabled.
    pub tabular: Option<tabular::store::Store>,
    /// The model directory.
    pub model_dir: PathBuf,
    /// The model's identity (also recorded in the index).
    pub identity: ModelIdentity,
    /// The model's dimension.
    pub dims: usize,
    /// The index's vector dimension: `dims` rounded up to a multiple of 32, zero-padded (the
    /// padding adds nothing to any score).
    pub index_dim: usize,
    /// The query embedder, loaded on an ordinary thread (normal priority).
    pub query: Arc<Embedder>,
    /// The retriever.
    pub retriever: Retriever,
    /// How the index reads files back (the retriever's reader; the hot-tier job reads chunk texts with it).
    pub source: Arc<dyn index::SourceReader + Send + Sync>,
    /// Admission control.
    pub admission: Admission,
    /// The convert worker.
    pub worker: Option<WorkerCommand>,
    /// The Google Drive files that exist for reads (the staged copies are deleted).
    pub drive_stats: Arc<gdrive::DriveStats>,
    ingest_embedder: Mutex<Option<Arc<Embedder>>>,
    /// Source ids registered in this run and not yet asked to be read (`POST /sources` does
    /// not ingest until `POST /sources/ingest`, as in Python).
    pub held: Mutex<std::collections::HashSet<String>>,
    /// When the last full pass (reconciliation or reindex) finished (RFC 3339 UTC).
    pub last_completed: RwLock<Option<String>>,
    /// The routing filters' cache and key (see [`crate::routing_state`]).
    pub routing: crate::routing_state::RoutingState,
    /// What the owner lets leave the device unasked (`egress.json`).
    pub egress: relay::egress::EgressControls,
    /// Set once shutdown has begun: a conversion killed by it is not recorded as a failure.
    pub stopping: std::sync::atomic::AtomicBool,
}

impl std::fmt::Debug for Node {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Node").field("home", &self.home).field("identity", &self.identity.to_string()).finish()
    }
}

/// Pads a model vector to the index's dimension.
pub fn pad(mut v: Vec<f32>, dim: usize) -> Vec<f32> {
    v.resize(dim, 0.0);
    v
}

/// The query embedder as the retriever sees it: vectors padded to the index's dimension.
pub struct PaddedQuery {
    inner: Arc<Embedder>,
    dim: usize,
}

impl QueryEmbedder for PaddedQuery {
    fn identity(&self) -> String {
        self.inner.identity().to_string()
    }
    fn dims(&self) -> usize {
        self.dim
    }
    fn embed_query(&self, text: &str) -> Result<Vec<f32>, String> {
        self.inner.embed_query(text).map(|v| pad(v, self.dim)).map_err(|e| e.to_string())
    }
    fn embed_passages(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>, String> {
        self.inner
            .embed_documents(texts)
            .map(|vs| vs.into_iter().map(|v| pad(v, self.dim)).collect())
            .map_err(|e| e.to_string())
    }
}

/// Why a node did not open.
#[derive(Debug)]
pub enum OpenError {
    /// The model directory could not be loaded.
    Model(String),
    /// The index was built with another model (or format); it must be rebuilt.
    ModelMismatch(String),
    /// Another store error.
    Store(String),
}

impl std::fmt::Display for OpenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            OpenError::Model(m) => write!(f, "embedding model: {m}"),
            OpenError::ModelMismatch(m) => write!(f, "{m}"),
            OpenError::Store(m) => write!(f, "store: {m}"),
        }
    }
}

impl std::error::Error for OpenError {}

impl Node {
    /// Opens the stores in `cfg.home`, loads the query embedder and checks the model against
    /// the index.
    pub fn open(cfg: Config) -> Result<Node, OpenError> {
        cfg.home.create().map_err(|e| OpenError::Store(format!("{}: {e}", cfg.home.base.display())))?;
        let mut opts = embed::Options::new(cfg.query_threads.max(1));
        opts.variant = Variant::Int8;
        let query = Arc::new(
            Embedder::load(&cfg.model_dir, opts)
                .map_err(|e| OpenError::Model(format!("{}: {e}", cfg.model_dir.display())))?,
        );
        let identity = query.identity().clone();
        let dims = query.dims();
        let index_dim = dims.div_ceil(32) * 32;
        let vectors = VectorConfig {
            model_id: identity.id.clone(),
            model_rev: identity.rev_string(),
            dim: index_dim,
            int8: None,
            hot: crate::hot::tier_from_env(),
        };
        let db = cfg.home.index_db();
        let index = Index::open(
            &db,
            Arc::new(retrieve::SharedTokenizer::default()),
            index::Options { vectors: Some(vectors), key: cfg.key.clone(), ..index::Options::default() },
        )
        .map_err(|e| match e {
            // The storage key is not the one the index was written with (lost keystore entry,
            // another computer's key, a plaintext index from before encryption). The index is
            // derived data: rebuilding it from the files loses nothing.
            index::Error::Incompatible { what: "encryption", found, .. } => OpenError::ModelMismatch(format!(
                "the index at {} cannot be read with this computer's storage key ({found}). This happens \
                 when the key in the OS keystore was removed or replaced, or the index came from \
                 elsewhere. Nothing is lost: the index is rebuilt from your files. Stop the node, \
                 move {} aside (or delete it), and start it again",
                db.display(),
                cfg.home.index_dir().display()
            )),
            index::Error::Incompatible { what, found, expected, .. } => OpenError::ModelMismatch(format!(
                "the index at {} was built with another {what} ({found}); this node has {expected}. \
                 The index has to be rebuilt: stop the node, move {} aside, and start it again \
                 (rebuilding beside the old index and swapping, RFC 0002 §6.3, is not implemented)",
                db.display(),
                cfg.home.index_dir().display()
            )),
            other => OpenError::Store(other.to_string()),
        })?;
        let tabular = if cfg.tabular {
            Some(
                tabular::store::Store::open(
                    cfg.home.tabular_db(),
                    tabular::store::StoreOptions { key: cfg.key.clone(), ..Default::default() },
                )
                .map_err(|e| match e {
                    tabular::Error::Key(p) => OpenError::ModelMismatch(format!(
                        "the tabular store in {} cannot be read with this computer's storage key ({p}). \
                             Nothing is lost: it is rebuilt from your files. Stop the node, move {} aside \
                             (or delete it), and start it again",
                        cfg.home.index_dir().display(),
                        cfg.home.index_dir().display()
                    )),
                    other => OpenError::Store(format!("tabular store: {other}")),
                })?,
            )
        } else {
            None
        };
        let registry = Registry::open(cfg.sources_file.clone().unwrap_or_else(|| cfg.home.sources_file()))
            .map_err(|e| OpenError::Store(format!("sources.json: {e}")))?;
        let ignore =
            SwarmIgnore::load(cfg.home.swarmignore()).map_err(|e| OpenError::Store(format!(".swarmignore: {e}")))?;
        let rules = Arc::new(Rules::load(&cfg.home.base));
        rules.set_links(crate::links::load(&cfg.home.links_file()));
        let padded: Arc<dyn QueryEmbedder> = Arc::new(PaddedQuery { inner: query.clone(), dim: index_dim });
        let drive_stats = gdrive::DriveStats::new();
        let source: Arc<dyn index::SourceReader + Send + Sync> =
            Arc::new(crate::drive::DriveAwareSource::new(drive_stats.clone(), &cfg.home.gdrive_root()));
        let retriever =
            Retriever::new(index.clone(), Some(padded), retrieve::Config::default()).with_source(source.clone());
        let egress = crate::egress::controls(&cfg.home);
        Ok(Node {
            home: cfg.home,
            registry,
            ignore,
            rules,
            index,
            tabular,
            model_dir: cfg.model_dir,
            identity,
            dims,
            index_dim,
            query,
            retriever,
            source,
            admission: Admission::default(),
            worker: cfg.worker,
            drive_stats,
            ingest_embedder: Mutex::new(None),
            held: Mutex::new(Default::default()),
            last_completed: RwLock::new(None),
            routing: Default::default(),
            egress,
            stopping: std::sync::atomic::AtomicBool::new(false),
        })
    }

    /// The ingest embedder, loaded on first use by the calling thread. Called from governor
    /// jobs, so ONNX Runtime's pool is created on a background-priority worker and inherits
    /// that priority (governor README, "Two embedders").
    ///
    /// `threads` is the pool size wanted now. A loaded embedder with another size is replaced
    /// (the governor raises it while the PC is idle and plugged in and lowers it again at
    /// once; jobs still holding the old one finish with it). 0 keeps whatever is loaded.
    pub fn ingest_embedder(&self, threads: usize) -> Result<Arc<Embedder>, String> {
        let mut slot = self.ingest_embedder.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(e) = slot.as_ref() {
            if threads == 0 || e.options().intra_threads == threads {
                return Ok(e.clone());
            }
        }
        let mut opts = embed::Options::new(threads.max(1));
        opts.variant = Variant::Int8;
        let e = Arc::new(Embedder::load(&self.model_dir, opts).map_err(|e| e.to_string())?);
        if e.identity() != &self.identity {
            return Err("the model directory changed while the node was running".into());
        }
        *slot = Some(e.clone());
        Ok(e)
    }

    /// Drops the ingest embedder (shutdown).
    pub fn release_ingest_embedder(&self) {
        self.ingest_embedder.lock().unwrap_or_else(|e| e.into_inner()).take();
    }
}
