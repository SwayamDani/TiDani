//! Google Drive on the node: the aligner's side of the `gdrive` crate. A Drive file is staged
//! under the Drive root (`<home>/.gdrive_cache/<id>/<name>`) while its job runs, goes through
//! the ordinary pipeline as a transient file (text kept in the index, tabular rows copied),
//! and is deleted again. The index source for the root is created like any other, but it is
//! not in the sources registry, so no watcher or scan ever touches it.

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering::SeqCst;
use std::sync::{Arc, Weak};

use gdrive::{DriveStats, Indexer, IngestResult, Jobs, LedgerOutcome, Stat};
use governor::{Class, JobContext, JobSpec, Priority};
use index::{FileStat, Outcome, SourceId, Status};
use ingest::admission::Caps;
use ingest::FileClass;

use crate::ingestor::Ingestor;
use crate::node::Node;
use crate::paths::key_of;
use crate::pipeline::{self, Done, Params};
use crate::sources::{Kind, Source};

/// The Drive root as a source (never registered).
fn drive_source(root: &Path) -> Source {
    Source { id: "gdrive".into(), path: key_of(root), kind: Kind::Directory }
}

/// Starts the Drive sync over `ing`'s node and attaches it to the ingestor (so the local API,
/// the retag and the stale requeues reach it). The caller stops it at shutdown.
pub fn start_syncer(
    ing: &Arc<Ingestor>,
    cfg: gdrive::Config,
    cloud: Arc<dyn gdrive::CloudApi>,
    cipher: Box<dyn gdrive::StateCipher>,
    clock: Arc<dyn relay::clock::Clock>,
    log: gdrive::Log,
) -> Arc<gdrive::Syncer> {
    let syncer = gdrive::Syncer::start(
        cfg,
        cloud,
        Arc::new(NodeIndexer::new(ing)),
        Arc::new(GovernorJobs::new(ing)),
        ing.node.drive_stats.clone(),
        cipher,
        clock,
        log,
    );
    ing.set_syncer(syncer.clone());
    // A rule change made while no sync was attached (an earlier run, or the first pull of this
    // one) left Drive rows at their old level; the sync's content check would never redo them,
    // since their content is unchanged.
    let stale = level_mismatches(ing);
    if !stale.is_empty() {
        syncer.reexamine(stale, None);
    }
    syncer
}

/// Indexed Drive rows whose stored level is not what the rules give now (the retag's test).
pub fn level_mismatches(ing: &Ingestor) -> Vec<String> {
    let node = &ing.node;
    let root = node.home.gdrive_root();
    let Ok(sid) = ing.sid(&drive_source(&root)) else { return Vec::new() };
    let Ok(reader) = node.index.reader() else { return Vec::new() };
    let mut out = Vec::new();
    let mut after = 0;
    while let Ok(page) = reader.ledger_page(Some(Status::Indexed), after, 500) {
        let Some(last) = page.last().map(|f| f.file_id) else { break };
        for f in page.into_iter().filter(|f| f.source_id == sid) {
            let levels = node.rules.for_file(&key_of(&root.join(&f.rel_path)));
            if !levels.ranges.is_empty()
                || f.level != crate::levels::to_index(levels.lowest())
                || crate::ingestor::tabular_level_differs(node, &f, &levels)
            {
                out.push(f.rel_path);
            }
        }
        after = last;
    }
    out
}

/// The [`Indexer`] over the node: the pipeline, the ledger and the governor's job keys.
pub struct NodeIndexer {
    node: Arc<Node>,
    // Weak: the ingestor holds the syncer, which holds this.
    ing: Weak<Ingestor>,
    root: PathBuf,
    source: Source,
    caps: Caps,
}

impl NodeIndexer {
    /// An indexer for the Drive root of `ing`'s node.
    pub fn new(ing: &Arc<Ingestor>) -> NodeIndexer {
        let root = ing.node.home.gdrive_root();
        NodeIndexer {
            node: ing.node.clone(),
            ing: Arc::downgrade(ing),
            source: drive_source(&root),
            root,
            caps: Caps::default(),
        }
    }

    fn sid(&self) -> Result<SourceId, String> {
        let ing = self.ing.upgrade().ok_or("the node is stopping")?;
        ing.sid(&self.source)
    }

    fn row_stat(&self, sid: SourceId, rel: &str) -> Option<(Status, Stat)> {
        let f = self.node.index.reader().ok()?.file_by_path(sid, rel).ok()??;
        Some((f.status, Stat { size: f.stat.size, mtime_ns: f.stat.mtime_ns }))
    }
}

impl Indexer for NodeIndexer {
    fn root(&self) -> &Path {
        &self.root
    }

    fn job_key(&self, rel: &str) -> String {
        match self.sid() {
            Ok(sid) => format!("{sid}:{rel}"),
            Err(_) => format!("gdrive:{rel}"),
        }
    }

    fn max_bytes(&self, rel: &str) -> Option<u64> {
        self.caps.per_class.get(&FileClass::from_path(Path::new(rel))).copied()
    }

    fn ingest(&self, ctx: &mut JobContext, rel: &str, force: bool) -> IngestResult {
        let Some(ing) = self.ing.upgrade() else { return IngestResult::Cancelled };
        let sid = match ing.sid(&self.source) {
            Ok(s) => s,
            Err(e) => return IngestResult::Failed(format!("index: {e}")),
        };
        let p = Params { force, transient: true, ..ing.params() };
        let result = pipeline::examine(&self.node, ctx, &self.source, sid, rel, p);
        ing.mark_unsettled();
        match result {
            Ok(Done::Indexed { chunks, .. }) => {
                ing.progress.chunks.fetch_add(chunks as u64, SeqCst);
                self.indexed_or_recorded(sid, rel)
            }
            Ok(Done::Unchanged) => self.indexed_or_recorded(sid, rel),
            Ok(Done::Recorded(Outcome::Skipped(reason))) => IngestResult::Recorded { skipped: true, reason },
            Ok(Done::Recorded(Outcome::Failed(reason))) => IngestResult::Recorded { skipped: false, reason },
            Ok(Done::Removed | Done::Absent) => IngestResult::Failed("staged file missing".into()),
            Ok(Done::Cancelled) => IngestResult::Cancelled,
            Err(pipeline::Failure(reason)) => IngestResult::Failed(reason),
        }
    }

    fn record(&self, rel: &str, outcome: LedgerOutcome) {
        let Ok(sid) = self.sid() else { return };
        let outcome = match outcome {
            LedgerOutcome::Skipped(r) => Outcome::Skipped(r),
            LedgerOutcome::Failed(r) => Outcome::Failed(r),
        };
        let _ = self.node.index.writer().record_outcome(sid, rel, FileStat { size: 0, mtime_ns: 0 }, None, &outcome);
    }

    fn remove(&self, rel: &str) {
        let Ok(sid) = self.sid() else { return };
        let _ = pipeline::remove(&self.node, sid, rel);
    }

    fn ledger(&self) -> Vec<(String, Stat)> {
        let Ok(sid) = self.sid() else { return Vec::new() };
        let Ok(reader) = self.node.index.reader() else { return Vec::new() };
        let mut out = Vec::new();
        let mut after = 0;
        while let Ok(page) = reader.ledger_page(None, after, 500) {
            let Some(last) = page.last().map(|f| f.file_id) else { break };
            out.extend(
                page.into_iter()
                    .filter(|f| f.source_id == sid)
                    .map(|f| (f.rel_path, Stat { size: f.stat.size, mtime_ns: f.stat.mtime_ns })),
            );
            after = last;
        }
        out
    }
}

impl NodeIndexer {
    fn indexed_or_recorded(&self, sid: SourceId, rel: &str) -> IngestResult {
        match self.row_stat(sid, rel) {
            Some((Status::Indexed, stat)) => IngestResult::Indexed { stat },
            Some((Status::Skipped, _)) | Some((Status::Failed, _)) | Some((Status::Stale, _)) | None => {
                IngestResult::Failed("ledger row missing after indexing".into())
            }
        }
    }
}

/// Counts a job as finished when its work is dropped (after it ran, or unrun).
struct FinishedGuard(Weak<Ingestor>);

impl Drop for FinishedGuard {
    fn drop(&mut self) {
        if let Some(ing) = self.0.upgrade() {
            ing.progress.finished.fetch_add(1, SeqCst);
        }
    }
}

/// The [`Jobs`] over the node's governor: Drive files are ordinary file jobs at background
/// priority, counted in the ingestor's progress.
pub struct GovernorJobs {
    ing: Weak<Ingestor>,
}

impl GovernorJobs {
    /// Jobs on `ing`'s governor.
    pub fn new(ing: &Arc<Ingestor>) -> GovernorJobs {
        GovernorJobs { ing: Arc::downgrade(ing) }
    }
}

impl Jobs for GovernorJobs {
    fn submit(&self, key: String, work: governor::Work) -> bool {
        let Some(ing) = self.ing.upgrade() else { return false };
        let guard = FinishedGuard(self.ing.clone());
        let work: governor::Work = Box::new(move |ctx| {
            let _guard = guard;
            work(ctx)
        });
        let spec = JobSpec::new(Class::IndexFile, key).priority(Priority::Low);
        match ing.gov.try_submit(spec, work) {
            Ok(governor::Submitted::Queued) => {
                ing.progress.queued.fetch_add(1, SeqCst);
                true
            }
            Ok(governor::Submitted::Coalesced) => true,
            Err(_) => false,
        }
    }
}

/// Reads for the retriever: the Drive root's files are answered from [`DriveStats`] (the staged
/// file is gone after its job); everything else is the real file system.
pub struct DriveAwareSource {
    stats: Arc<DriveStats>,
    root: String,
}

impl DriveAwareSource {
    /// A source answering for the Drive root `root` (as the index records it).
    pub fn new(stats: Arc<DriveStats>, root: &Path) -> DriveAwareSource {
        DriveAwareSource { stats, root: key_of(root) }
    }
}

impl index::SourceReader for DriveAwareSource {
    fn stat(&self, root: &str, rel_path: &str) -> std::io::Result<FileStat> {
        if root == self.root {
            return match self.stats.get(rel_path) {
                Some(s) => Ok(FileStat { size: s.size, mtime_ns: s.mtime_ns }),
                None => Err(std::io::ErrorKind::NotFound.into()),
            };
        }
        index::FsSource.stat(root, rel_path)
    }

    fn read_range(&self, root: &str, rel_path: &str, start: usize, end: usize) -> std::io::Result<Vec<u8>> {
        if root == self.root {
            return Err(std::io::Error::other("a Drive file's text is stored in the index"));
        }
        index::FsSource.read_range(root, rel_path, start, end)
    }
}
