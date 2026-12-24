//! Google Drive, Path A (OAuth My Drive), for the node: a port of the Python aligner's
//! `connectors/google_drive/sync.py` and `sources/gdrive_registry.py`.
//!
//! The node holds **no Google credential**. The cloud keeps the OAuth client secret and each
//! person's refresh token (sealed in their AccountDO) and calls Google itself; the node asks the
//! cloud, with a fresh node API token signed by its device key per request, for
//!
//! - `GET /connectors/gdrive/oauth/synced`: the files the owner registered for this node, and
//! - `GET /connectors/gdrive/oauth/files/{id}/export`: one file's content (Google Docs and
//!   Slides as `text/plain`, Sheets as `text/csv`, anything else as stored).
//!
//! Every downloaded file is written to a private staging file under the Drive root
//! (`<home>/.gdrive_cache/<file_id>/<name><ext>`, the Python cache's layout), run through the
//! node's ordinary pipeline as a governor job (admission, the isolated converters, the tabular
//! store, the classification rules on that path, the ledger), and deleted again: the index keeps
//! the converted text (`store_text`) and the tabular store the rows, so no copy of a Drive file
//! outlives its job (README, "Cache").
//!
//! The crate does not depend on the index, the model or the aligner binary: what it needs from
//! them is the [`Indexer`] trait, and background work goes through [`Jobs`].

pub mod api;
pub mod backoff;
pub mod formats;
pub mod state;
pub mod sync;

use std::path::Path;
use std::sync::{Arc, RwLock};

pub use api::{ApiError, CloudApi, Download, HttpCloud, SyncedFile};
pub use state::{Aead, StateCipher};
pub use sync::{Config, Status, Syncer, Trigger};

/// The Drive root's directory name inside the node's home (the Python aligner's).
pub const CACHE_DIR: &str = ".gdrive_cache";

/// Size and modification time of a file as the index's ledger records them (`index::FileStat`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Stat {
    /// Bytes.
    pub size: u64,
    /// Nanoseconds since the epoch.
    pub mtime_ns: i64,
}

/// How one pipeline run on a staged file ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IngestResult {
    /// Indexed; `stat` is the ledger's stat for the file (what reads are checked against).
    Indexed {
        /// The ledger's stat.
        stat: Stat,
    },
    /// The pipeline recorded `skipped` or `failed` with this reason in the ledger.
    Recorded {
        /// `true`: skipped; `false`: failed.
        skipped: bool,
        /// The ledger's reason.
        reason: String,
    },
    /// The job was cancelled (shutdown, superseded); nothing recorded.
    Cancelled,
    /// The pipeline could not finish; the caller records `failed` with this reason.
    Failed(String),
}

/// A ledger state written without running the pipeline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LedgerOutcome {
    /// `skipped` with a reason.
    Skipped(String),
    /// `failed` with a reason.
    Failed(String),
}

/// What the sync needs from the node (implemented by the aligner binary).
pub trait Indexer: Send + Sync + 'static {
    /// The Drive root: files are staged at `root/rel` while their job runs.
    fn root(&self) -> &Path;
    /// The governor job key for `rel` (the aligner's `"{source_id}:{rel}"`, so the governor's
    /// own outcomes — timeout, panic, too large — land on the right ledger row).
    fn job_key(&self, rel: &str) -> String;
    /// The admission cap for a file at `rel` (its class's), `None` for no cap.
    fn max_bytes(&self, rel: &str) -> Option<u64>;
    /// Runs the pipeline on the staged file `root/rel` (transient: text stored in the index,
    /// no move inference, tabular rows copied). `force` re-indexes even when unchanged.
    fn ingest(&self, ctx: &mut governor::JobContext, rel: &str, force: bool) -> IngestResult;
    /// Writes a ledger state for `rel` without content (download refused, failed, ...).
    fn record(&self, rel: &str, outcome: LedgerOutcome);
    /// Removes everything indexed for `rel`: ledger row, chunks, vectors, tables.
    fn remove(&self, rel: &str);
    /// Every ledger row under the Drive root, with its stat (startup consistency check).
    fn ledger(&self) -> Vec<(String, Stat)>;
}

/// Where background work goes (implemented over the aligner's governor).
pub trait Jobs: Send + Sync + 'static {
    /// Queues `work` under `key` at background priority; `false` if the queue refused it
    /// (full, shutting down): the sync tries again later.
    fn submit(&self, key: String, work: governor::Work) -> bool;
}

/// The Drive files that exist for reads, with the stat their ledger row holds. The node's
/// `index::SourceReader` answers `stat` for the Drive root from here (the staged file itself
/// is gone after its job); a file missing here reads as gone, so its chunks are never served.
#[derive(Debug, Default)]
pub struct DriveStats {
    map: RwLock<std::collections::HashMap<String, Stat>>,
}

impl DriveStats {
    /// An empty set.
    pub fn new() -> Arc<DriveStats> {
        Arc::new(DriveStats::default())
    }
    /// The stat of `rel`, if it is a present Drive file.
    pub fn get(&self, rel: &str) -> Option<Stat> {
        self.map.read().unwrap_or_else(|e| e.into_inner()).get(rel).copied()
    }
    /// Sets the stat of `rel`.
    pub fn set(&self, rel: &str, stat: Stat) {
        self.map.write().unwrap_or_else(|e| e.into_inner()).insert(rel.to_string(), stat);
    }
    /// Forgets `rel`.
    pub fn remove(&self, rel: &str) {
        self.map.write().unwrap_or_else(|e| e.into_inner()).remove(rel);
    }
    /// Forgets everything.
    pub fn clear(&self) {
        self.map.write().unwrap_or_else(|e| e.into_inner()).clear();
    }
    /// How many files are present.
    pub fn len(&self) -> usize {
        self.map.read().unwrap_or_else(|e| e.into_inner()).len()
    }
    /// Whether none are.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// A log sink. Never given a token, a header, a URL with a query, a file name or file content:
/// Drive file ids, counts and error kinds only.
pub type Log = Arc<dyn Fn(&str) + Send + Sync>;
