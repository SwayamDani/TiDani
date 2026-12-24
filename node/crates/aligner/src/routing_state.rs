//! The routing filters' cache and the key they were built with, shared by the profile
//! source (which builds and sends them), the ingest hook (which adds new chunks' terms) and
//! the governor job (which re-clusters and rebuilds when due). See [`crate::routing`] for the
//! policies; this is only the plumbing.
//!
//! The routing key lives here in memory only: it is never logged, written to disk or sent.
//! `Debug` redacts it.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::Mutex;

use index::{Index, PreparedFile, Reader};

use crate::levels::from_index;
use crate::pipeline::band_range;
use crate::routing::{self, Filters};

/// A routing key and its id, as the cloud sent them.
#[derive(Clone, PartialEq, Eq)]
pub struct KeyInUse {
    /// The key's id (goes into every filter).
    pub key_id: String,
    /// The key.
    pub key: [u8; 32],
}

impl std::fmt::Debug for KeyInUse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KeyInUse").field("key_id", &self.key_id).field("key", &"<redacted>").finish()
    }
}

/// Each band's actual level bounds, as the clearance labels a frame carries.
pub type BandLabels = BTreeMap<u8, (String, String)>;

/// The labels of every band that has chunks: the lowest and highest chunk level in it (not
/// the tier's nominal range, or an asker whose level is inside the tier could never read the
/// band: the router reads only bands with `hi` at or below the asker's level).
pub fn band_labels(reader: &Reader<'_>) -> Result<BandLabels, String> {
    let levels = reader.band_levels().map_err(|e| e.to_string())?;
    Ok(levels
        .into_iter()
        .map(|b| (b.band, (from_index(b.min_level).to_string(), from_index(b.max_level).to_string())))
        .collect())
}

/// The cache of built filters.
#[derive(Default)]
pub struct RoutingState {
    cache: Mutex<Option<Filters>>,
    key: Mutex<Option<KeyInUse>>,
    /// An incremental add found the cache busy (a build under way): rebuild once more.
    missed: AtomicBool,
}

impl std::fmt::Debug for RoutingState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RoutingState").field("has_filters", &self.has_filters()).finish()
    }
}

fn label_of(labels: &BandLabels, band: u8) -> (String, String) {
    labels.get(&band).cloned().unwrap_or_else(|| {
        let (lo, hi) = band_range(band);
        (from_index(lo).to_string(), from_index(hi).to_string())
    })
}

/// Whether any band's current labels differ from those its filters were keyed with.
fn labels_moved(filters: &Filters, labels: &BandLabels) -> bool {
    filters.bands.iter().any(|(band, bf)| labels.get(band).is_some_and(|l| *l != bf.labels))
}

impl RoutingState {
    /// Whether filters are cached.
    pub fn has_filters(&self) -> bool {
        self.cache.lock().unwrap_or_else(|e| e.into_inner()).is_some()
    }

    /// Remembers the routing key in use (for the governor's rebuilds).
    pub fn remember_key(&self, key_id: &str, key: &[u8; 32]) {
        *self.key.lock().unwrap_or_else(|e| e.into_inner()) = Some(KeyInUse { key_id: key_id.to_string(), key: *key });
    }

    /// Forgets the key and the filters.
    pub fn forget(&self) {
        self.key.lock().unwrap_or_else(|e| e.into_inner()).take();
        self.cache.lock().unwrap_or_else(|e| e.into_inner()).take();
    }

    /// Runs `f` on the filters, building them first when they are missing, were built under
    /// another key, a band's level bounds moved, an incremental add was missed, or any chunk
    /// was removed since the last build. The last rule is the level rule: a removed chunk may
    /// be one whose level was raised (a retag re-indexes it) or a file the owner deleted, and a
    /// Bloom filter cannot forget, so a filter that still holds its terms must not be sent.
    /// The profile is computed at most once a minute, which bounds the cost. Blocking: call
    /// from a blocking thread.
    pub fn with_filters<T>(
        &self,
        index: &Index,
        key_id: &str,
        key: &[u8; 32],
        f: impl FnOnce(&Filters, &BandLabels) -> T,
    ) -> Result<T, String> {
        self.remember_key(key_id, key);
        let mut guard = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        let reader = index.reader().map_err(|e| e.to_string())?;
        let labels = band_labels(&reader)?;
        let (_, removed) = reader.filter_counters().map_err(|e| e.to_string())?;
        let stale = match guard.as_ref() {
            None => true,
            Some(c) => {
                !c.built_with(key_id, key) || labels_moved(c, &labels) || self.missed.load(SeqCst) || removed > 0
            }
        };
        if stale {
            *guard = Some(self.build(index, &reader, key_id, key, &labels)?);
        }
        let Some(filters) = guard.as_ref() else { return Err("no filters".into()) };
        Ok(f(filters, &labels))
    }

    fn build(
        &self,
        index: &Index,
        reader: &Reader<'_>,
        key_id: &str,
        key: &[u8; 32],
        labels: &BandLabels,
    ) -> Result<Filters, String> {
        // Cleared before the counters are read: an add that finds the cache busy from here
        // on sets it again and asks for one more rebuild.
        self.missed.store(false, SeqCst);
        let (changes, removed) = reader.filter_counters().map_err(|e| e.to_string())?;
        let owned = labels.clone();
        let lab = move |band: u8| label_of(&owned, band);
        let (filters, _stats) = Filters::build(reader, key, key_id, &lab)?;
        index.consume_filter_counters(changes, removed).map_err(|e| e.to_string())?;
        Ok(filters)
    }

    /// A file was indexed: adds its chunks' terms to their bands' filters and its name to the
    /// names filter of its lowest band. Cheap, and never waits for a build in progress.
    pub fn note_indexed(&self, prepared: &PreparedFile, rel_path: &str) {
        let mut guard = match self.cache.try_lock() {
            Ok(g) => g,
            Err(std::sync::TryLockError::Poisoned(p)) => p.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => {
                self.missed.store(true, SeqCst);
                return;
            }
        };
        let Some(filters) = guard.as_mut() else { return };
        let mut lowest: Option<u8> = None;
        for (band, _level, terms) in prepared.chunk_terms() {
            filters.add_chunk_terms(band, terms.iter().map(String::as_str));
            lowest = Some(lowest.map_or(band, |b| b.min(band)));
        }
        if let Some(band) = lowest {
            filters.add_file_name(band, rel_path);
        }
    }

    /// The governor job: re-clusters bands that are due, then rebuilds the filters if there
    /// are some and a rebuild is due (or the bounds moved, or an add was missed). Returns
    /// whether it wrote to the index (a re-clustering, or the rebuild's counter settlement),
    /// so the caller can settle the log again.
    pub fn maintain(&self, index: &Index) -> Result<bool, String> {
        let reclustered = !routing::maintain_clusters(index)?.is_empty();
        let Some(key) = self.key.lock().unwrap_or_else(|e| e.into_inner()).clone() else { return Ok(reclustered) };
        let mut guard = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        let Some(current) = guard.as_ref() else { return Ok(reclustered) };
        let reader = index.reader().map_err(|e| e.to_string())?;
        let (changes, removed) = reader.filter_counters().map_err(|e| e.to_string())?;
        let total = reader.chunk_total().map_err(|e| e.to_string())?;
        let labels = band_labels(&reader)?;
        let due = routing::rebuild_due(current, removed, changes, total)
            || !current.built_with(&key.key_id, &key.key)
            || labels_moved(current, &labels)
            || self.missed.load(SeqCst);
        if !due {
            return Ok(reclustered);
        }
        *guard = Some(self.build(index, &reader, &key.key_id, &key.key, &labels)?);
        Ok(true)
    }
}
