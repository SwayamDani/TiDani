//! The hot tier at work (RFC 0002 §3.9): files that queries return get 4-bit codes in the background, so
//! the next query over them ranks with near-float32 vectors.
//!
//! The flow, all in memory until the governor lets it run:
//!
//! 1. A search hands the files of its relevant hits to [`Ingestor::note_queried`].
//! 2. That queues them and submits one `Promote` job (coalesced by key). The job records the hits in the index
//!    (`hot_note_queried`), then for each file that lacks codes re-embeds the missing texts from their chunk
//!    text and stores the codes (`hot_promote`), checking for cancellation or the time limit between batches.
//! 3. When the governor is idle, [`Ingestor::demote_idle_if_due`] queues a `Demote` job that drops the codes
//!    of files nobody has queried for [`IDLE_DEMOTE_SECS`]. Promotion past `max_slots` already demotes the
//!    least recently queried files.
//!
//! Because the work is a governor job it obeys the same CPU budget as indexing: paused or slowed while the
//! user is busy, embedder threads from the budget, lower scheduling priority.

use std::sync::atomic::Ordering::SeqCst;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use governor::{Class, JobContext, JobSpec, Outcome, Priority};
use index::{FileId, HotTier, ReadOutcome};

use crate::ingestor::Ingestor;
use crate::node::pad;

/// The node's hot tier. `seed` fixes the rotation of the 4-bit codes (part of the index format).
///
/// `max_slots`: 200,000 texts hold a code at once. A code is `dim / 2` bytes (192 B at 384 dimensions), so the
/// tier is at most about 38 MB on disk. 200k texts is roughly 50 to 100 thousand pages of prose, more than the
/// files a user asks about in a month, so the cap is a safety bound and not the usual working point.
///
/// `max_file_slots`: a file with more than 2,000 texts (several hundred thousand tokens) is never promoted:
/// one huge file would evict everything else, and its results are still ranked by the sign-bit tier.
pub const HOT_TIER: HotTier = HotTier { seed: 0x4854_4945_5231_0001, max_slots: 200_000, max_file_slots: 2_000 };

/// Files nobody queried for this long lose their codes (30 days).
pub const IDLE_DEMOTE_SECS: i64 = 30 * 24 * 3600;

/// The idle sweep runs at most this often (seconds).
const SWEEP_EVERY_SECS: i64 = 6 * 3600;

/// Texts embedded per model call.
const BATCH: usize = 8;

/// The tier the node opens its index with: none unless `TIDANI_HOT_TIER=on`. Off by default (decided
/// 2026-12-08): it lifts the dense lane, but the fused result only a little, too little for background
/// re-embedding on every node. Comparison runs turn it on.
pub fn tier_from_env() -> Option<HotTier> {
    match std::env::var("TIDANI_HOT_TIER") {
        Ok(v) if matches!(v.as_str(), "on" | "1" | "true") => Some(HOT_TIER),
        _ => None,
    }
}

pub(crate) fn now_secs() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

impl Ingestor {
    /// Records that a search returned results from `files` and queues the promotion of those that need codes.
    /// Cheap: only memory is touched on the caller's thread.
    pub fn note_queried(self: &Arc<Self>, files: Vec<FileId>) {
        if files.is_empty() || !self.node.index.has_hot_tier() {
            return;
        }
        self.hot_pending.lock().unwrap_or_else(|e| e.into_inner()).extend(files);
        self.submit_hot();
    }

    fn submit_hot(self: &Arc<Self>) {
        let weak = Arc::downgrade(self);
        let work: governor::Work = Box::new(move |ctx| {
            let Some(me) = weak.upgrade() else { return Outcome::Done };
            let out = me.run_hot(ctx);
            // Files queued while this job ran, behind a coalesced submission.
            if !me.hot_pending.lock().unwrap_or_else(|e| e.into_inner()).is_empty() {
                me.submit_hot();
            }
            out
        });
        let spec = JobSpec::new(Class::Promote, "hot").priority(Priority::Low);
        let _ = self.gov.try_submit(spec, work);
    }

    fn run_hot(&self, ctx: &mut JobContext) -> Outcome {
        loop {
            let batch: Vec<FileId> = self.hot_pending.lock().unwrap_or_else(|e| e.into_inner()).drain().collect();
            if batch.is_empty() {
                return Outcome::Done;
            }
            let want = match self.node.index.writer().hot_note_queried(&batch, now_secs()) {
                Ok(w) => w,
                Err(e) => {
                    log_err("recording hot-tier hits failed", e);
                    return Outcome::Done;
                }
            };
            for (i, &file) in want.iter().enumerate() {
                match self.promote_file(ctx, file) {
                    Ok(true) => {}
                    Ok(false) => {
                        // Interrupted: put the rest back for the next run.
                        self.hot_pending.lock().unwrap_or_else(|e| e.into_inner()).extend(want[i..].iter().copied());
                        return Outcome::Cancelled;
                    }
                    Err(e) => log_err("hot-tier promotion failed", e),
                }
            }
        }
    }

    /// Embeds and codes the missing texts of `file`. `Ok(false)` when interrupted (what was embedded is kept).
    pub(crate) fn promote_file(&self, ctx: &mut JobContext, file: FileId) -> Result<bool, String> {
        let node = &self.node;
        let miss = node.index.reader().and_then(|r| r.hot_missing(file)).map_err(|e| e.to_string())?;
        if miss.is_empty() {
            return Ok(true);
        }
        let embedder = node.ingest_embedder(self.embed_threads_now()).map_err(|e| format!("embedding model: {e}"))?;
        let mut vectors: Vec<(i64, Vec<f32>)> = Vec::with_capacity(miss.len());
        let mut complete = true;
        for batch in miss.chunks(BATCH) {
            if ctx.check().is_err() {
                complete = false;
                break;
            }
            let mut ids = Vec::with_capacity(batch.len());
            let mut texts = Vec::with_capacity(batch.len());
            {
                let reader = node.index.reader().map_err(|e| e.to_string())?;
                for m in batch {
                    // A changed file reads as stale: skipped; it is re-indexed and promoted by its next hit.
                    if let Ok(ReadOutcome::Text(t)) = reader.read_chunk(m.chunk_id, i64::MAX, &*node.source) {
                        ids.push(m.text_id);
                        texts.push(t);
                    }
                }
            }
            if texts.is_empty() {
                continue;
            }
            let refs: Vec<&str> = texts.iter().map(String::as_str).collect();
            let vs = embedder.embed_documents(&refs).map_err(|e| format!("embedding: {e}"))?;
            vectors.extend(ids.into_iter().zip(vs.into_iter().map(|v| pad(v, node.index_dim))));
        }
        if !vectors.is_empty() {
            node.index.writer().hot_promote(file, &vectors, now_secs()).map_err(|e| e.to_string())?;
            self.mark_unsettled();
        }
        Ok(complete)
    }

    /// Queues the idle sweep when it is due: drops the codes of files not queried for [`IDLE_DEMOTE_SECS`].
    /// Called at the idle moment of the settle loop.
    pub(crate) fn demote_idle_if_due(self: &Arc<Self>) {
        if !self.node.index.has_hot_tier() {
            return;
        }
        let now = now_secs();
        let last = self.last_hot_sweep.load(SeqCst);
        if now - last < SWEEP_EVERY_SECS || self.last_hot_sweep.compare_exchange(last, now, SeqCst, SeqCst).is_err() {
            return;
        }
        let weak = Arc::downgrade(self);
        let work: governor::Work = Box::new(move |_ctx| {
            if let Some(me) = weak.upgrade() {
                if let Err(e) = me.demote_idle(now_secs() - IDLE_DEMOTE_SECS) {
                    log_err("hot-tier demotion failed", e);
                }
            }
            Outcome::Done
        });
        let _ = self.gov.try_submit(JobSpec::new(Class::Demote, "hot-sweep"), work);
    }

    /// Drops the codes of files last queried before `idle_before` (unix seconds). Returns how many files.
    pub fn demote_idle(&self, idle_before: i64) -> Result<usize, String> {
        let gone = self.node.index.writer().hot_demote_idle(idle_before).map_err(|e| e.to_string())?;
        if !gone.is_empty() {
            self.mark_unsettled();
        }
        Ok(gone.len())
    }
}

fn log_err(what: &'static str, e: impl std::fmt::Display) {
    crate::nodelog::event(crate::nodelog::Level::Warn, what, &[crate::nodelog::local("error", e)]);
}
