//! What the routing profile (`node_profile` v3) is built from: several centroids per band
//! from the index's codebook clusters, and two keyed Bloom filters per band (RFC 0002 §9).
//!
//! **Centroids.** The index keeps exact per-(band, cluster) sign-bit sums under insert and
//! delete; a cluster is a pure function of a chunk's stored code and its band's codebook.
//! [`recluster_due`] decides when a band's codebook is rebuilt ([`maintain`], a governor job
//! on idle). A centroid is exported only for a cluster of at least [`MIN_CLUSTER_CHUNKS`];
//! smaller clusters are pooled into one "rest" centroid when the pool reaches that size.
//!
//! **Filters.** Per band, a *terms* filter of the identifier-like terms (folded,
//! `is_gate_term`) whose global document frequency is at most [`MAX_DF`], from chunks in
//! that band only; and a *names* filter of the [`name_entries`] of every file whose lowest
//! chunk is in that band. Each filter has its own key ([`filter_key`] of the workspace's
//! routing key, kind and band labels). Sized for [`TARGET_FPR`] (about 9.6 bits a term) with
//! a quarter of headroom for incremental adds, never above [`MAX_TERM_FILTER_BITS`] /
//! [`MAX_NAME_FILTER_BITS`]. Over the cap, the most common terms (highest band document
//! frequency) are dropped first, ties by keyed hash: the gate lane exists for rare exact
//! identifiers, and a term in many chunks is the one most likely found by the other signals.
//! Holding the false-positive rate rather than letting it rise keeps the lane from adding
//! nodes to every question.
//!
//! **Rebuild.** New chunks' terms are added to the cached filters as they are indexed
//! ([`Filters::add_chunk_terms`]); deletes cannot be removed from a Bloom filter. Two rules:
//! the idle governor job rebuilds when chunks removed since the last build reach
//! [`REBUILD_REMOVED_FRACTION`] of the index (at least [`REBUILD_MIN_REMOVED`]), when an add
//! overflows a filter's planned capacity or lands in a band that had no filter, when the
//! routing key changes, or when anything changed and the last build is older than
//! [`REBUILD_MAX_AGE`]; and, whatever the fraction, a profile is never *sent* with filters built
//! before a chunk removal (`RoutingState::with_filters` rebuilds first), because a removed chunk
//! may be one whose level was raised, and its terms must leave the lower band (level rule).

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use index::{BandSums, Reader};
use swarm_tokenizer::{filter_key, is_gate_term, keyed_hash, name_entries, Bloom, FilterKind, TOKENIZER_VERSION};

/// A centroid is exported only when it averages at least this many chunks (RFC 0001 §10.2).
pub const MIN_CLUSTER_CHUNKS: i64 = 20;
/// Centroids per band in a v3 profile (contract cap).
pub const MAX_CENTROIDS: usize = 16;
/// Target false-positive rate of every filter.
pub const TARGET_FPR: f64 = 0.01;
/// Terms in more chunks than this are not routing identifiers.
pub const MAX_DF: u64 = 256;
/// Contract caps on filter sizes, in bits.
pub const MAX_TERM_FILTER_BITS: u32 = 262_144;
/// See [`MAX_TERM_FILTER_BITS`].
pub const MAX_NAME_FILTER_BITS: u32 = 65_536;
/// Headroom left in a filter for incremental adds, as a fraction of the terms built with.
pub const HEADROOM: f64 = 0.25;
/// Rebuild once this fraction of the index's chunks was removed since the last build.
pub const REBUILD_REMOVED_FRACTION: f64 = 0.05;
/// ... and at least this many.
pub const REBUILD_MIN_REMOVED: i64 = 32;
/// Rebuild when anything changed and the filters are older than this.
pub const REBUILD_MAX_AGE: Duration = Duration::from_secs(30 * 60);
/// Chunks per cluster the codebook aims at; the band gets `n / CHUNKS_PER_CLUSTER` clusters,
/// 1 to [`MAX_CODEBOOK_K`].
pub const CHUNKS_PER_CLUSTER: i64 = 50;
/// Most codebook clusters per band. On the router lab's topic nodes a few k-means centroids
/// per band route better than one, and better than bucketing by code bits (LSH); past K = 4
/// nothing more is gained, so 4 and 8 route alike; 8 is kept for nodes with more topics than those single-topic shards, at
/// half the size and re-clustering time of 16. The contract allows up to [`MAX_CENTROIDS`].
pub const MAX_CODEBOOK_K: usize = 8;
/// Re-cluster when a band's size moved by this fraction since its codebook was built.
pub const RECLUSTER_DRIFT: f64 = 0.5;

/// Terms a filter of `bits` holds at [`TARGET_FPR`] (inverse of the sizing rule).
pub fn capacity_for_bits(bits: u32) -> usize {
    let ln2 = std::f64::consts::LN_2;
    (f64::from(bits) * ln2 * ln2 / -TARGET_FPR.ln()).floor() as usize
}

/// A filter sized for `n` terms plus headroom, at most `max_bits`, and the number of terms it
/// is planned to hold.
fn sized(n: usize, max_bits: u32) -> (Bloom, usize) {
    let cap = capacity_for_bits(max_bits);
    let planned = ((n as f64 * (1.0 + HEADROOM)).ceil() as usize + 16).min(cap).max(n.min(cap));
    let mut want = planned;
    loop {
        let b = Bloom::with_capacity(want, TARGET_FPR);
        if b.bit_count() <= max_bits || want <= 1 {
            return (b, want);
        }
        want -= (want / 64).max(1);
    }
}

/// One band's filter and its bookkeeping.
#[derive(Debug, Clone)]
pub struct BandFilter {
    /// The filter.
    pub bloom: Bloom,
    /// Its key (derived; never leaves the device).
    key: [u8; 32],
    /// Distinct entries inserted.
    pub inserted: usize,
    /// Entries it was sized for.
    pub capacity: usize,
    /// Entries left out because of the size cap.
    pub dropped: usize,
}

impl BandFilter {
    fn insert(&mut self, term: &str) {
        self.bloom.insert_hash(&keyed_hash(&self.key, term));
        self.inserted += 1;
    }
}

/// Both filters of a band.
#[derive(Debug, Clone, Default)]
pub struct BandFilters {
    /// The band's `lo`, `hi` labels the keys were derived from. When the band's level bounds
    /// move, these filters can no longer be sent under the new labels: rebuild.
    pub labels: (String, String),
    /// Identifier-like terms.
    pub terms: Option<BandFilter>,
    /// File names.
    pub names: Option<BandFilter>,
}

/// The band labels (`lo`, `hi`, canonical clearances) a band's keys are derived from.
pub type Labels = dyn Fn(u8) -> (String, String);

/// Every band's filters, built under one routing key.
#[derive(Debug, Clone)]
pub struct Filters {
    /// The routing key's id.
    pub key_id: String,
    /// The tokeniser version the filters were built with.
    pub tokenizer_version: u32,
    /// Per band.
    pub bands: BTreeMap<u8, BandFilters>,
    /// When built.
    pub built_at: Instant,
    /// How long the build took.
    pub took: Duration,
    /// An incremental add could not be absorbed: rebuild.
    pub overflowed: bool,
    routing_key: [u8; 32],
}

/// Build statistics, for measurements and the local API.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BuildStats {
    /// Distinct identifier-like terms seen (all bands).
    pub terms: u64,
    /// (band, inserted, dropped) for the terms filters.
    pub term_bands: Vec<(u8, usize, usize)>,
    /// (band, inserted, dropped) for the names filters.
    pub name_bands: Vec<(u8, usize, usize)>,
}

fn new_filter(
    routing_key: &[u8; 32],
    kind: FilterKind,
    labels: &Labels,
    band: u8,
    n: usize,
    max_bits: u32,
) -> BandFilter {
    let (lo, hi) = labels(band);
    let key = filter_key(routing_key, kind, &lo, &hi);
    let (bloom, capacity) = sized(n, max_bits);
    BandFilter { bloom, key, inserted: 0, capacity, dropped: 0 }
}

/// Keeps at most `cap` candidates, the lowest document frequency first (ties by keyed hash,
/// so the choice is stable and says nothing about spelling order). Returns how many went.
fn keep_rarest(terms: &mut Vec<(u64, String)>, cap: usize, key: &[u8; 32]) -> usize {
    if terms.len() <= cap {
        return 0;
    }
    terms.sort_by_cached_key(|(df, t)| (*df, keyed_hash(key, t)));
    let dropped = terms.len() - cap;
    terms.truncate(cap);
    dropped
}

/// Fills one filter from `(band df, term)` candidates, dropping the most common first.
fn fill(
    routing_key: &[u8; 32],
    kind: FilterKind,
    labels: &Labels,
    band: u8,
    mut terms: Vec<(u64, String)>,
    max_bits: u32,
) -> BandFilter {
    let mut f = new_filter(routing_key, kind, labels, band, terms.len(), max_bits);
    f.dropped = keep_rarest(&mut terms, capacity_for_bits(max_bits), &f.key);
    for (_, t) in &terms {
        f.insert(t);
    }
    f
}

impl Filters {
    /// Builds every band's filters from the index's current state.
    pub fn build(
        reader: &Reader<'_>,
        routing_key: &[u8; 32],
        key_id: &str,
        labels: &Labels,
    ) -> Result<(Filters, BuildStats), String> {
        let start = Instant::now();
        let mut terms: BTreeMap<u8, Vec<(u64, String)>> = BTreeMap::new();
        let seen = reader
            .scan_band_term_strings(MAX_DF, &|t: &str| is_gate_term(t), |term: &str, band: u8, df: u64| {
                terms.entry(band).or_default().push((df, term.to_string()));
            })
            .map_err(|e| e.to_string())?;
        let mut names: BTreeMap<u8, BTreeSet<String>> = BTreeMap::new();
        reader
            .file_names_by_band(|rel: &str, band: u8| {
                let base = rel.rsplit('/').next().unwrap_or(rel);
                names.entry(band).or_default().extend(name_entries(base));
            })
            .map_err(|e| e.to_string())?;
        let mut stats = BuildStats { terms: seen, ..BuildStats::default() };
        let mut bands: BTreeMap<u8, BandFilters> = BTreeMap::new();
        for (band, t) in terms {
            let f = fill(routing_key, FilterKind::Terms, labels, band, t, MAX_TERM_FILTER_BITS);
            stats.term_bands.push((band, f.inserted, f.dropped));
            let b = bands.entry(band).or_default();
            b.labels = labels(band);
            b.terms = Some(f);
        }
        for (band, n) in names {
            // File names have no document frequency; order by keyed hash only.
            let f = fill(
                routing_key,
                FilterKind::Names,
                labels,
                band,
                n.into_iter().map(|s| (0, s)).collect(),
                MAX_NAME_FILTER_BITS,
            );
            stats.name_bands.push((band, f.inserted, f.dropped));
            let b = bands.entry(band).or_default();
            b.labels = labels(band);
            b.names = Some(f);
        }
        Ok((
            Filters {
                key_id: key_id.to_string(),
                tokenizer_version: TOKENIZER_VERSION,
                bands,
                built_at: Instant::now(),
                took: start.elapsed(),
                overflowed: false,
                routing_key: *routing_key,
            },
            stats,
        ))
    }

    /// Whether these filters were built with this routing key.
    pub fn built_with(&self, key_id: &str, routing_key: &[u8; 32]) -> bool {
        self.key_id == key_id && &self.routing_key == routing_key
    }

    /// Adds a newly indexed chunk's terms (the index's own, folded) to its band's terms
    /// filter. A band without a filter, or a filter past its planned capacity, marks the
    /// filters for a rebuild instead.
    pub fn add_chunk_terms<'t>(&mut self, band: u8, terms: impl IntoIterator<Item = &'t str>) {
        let gate: Vec<&str> = terms.into_iter().filter(|t| is_gate_term(t)).collect();
        if gate.is_empty() {
            return;
        }
        match self.bands.get_mut(&band).and_then(|b| b.terms.as_mut()) {
            Some(f) => {
                for t in gate {
                    if f.bloom.contains_hash(&keyed_hash(&f.key, t)) {
                        continue;
                    }
                    if f.inserted >= f.capacity {
                        self.overflowed = true;
                        return;
                    }
                    f.insert(t);
                }
            }
            None => self.overflowed = true,
        }
    }

    /// Adds a newly indexed file's name to the names filter of its lowest band.
    pub fn add_file_name(&mut self, band: u8, rel_path: &str) {
        let base = rel_path.rsplit('/').next().unwrap_or(rel_path);
        match self.bands.get_mut(&band).and_then(|b| b.names.as_mut()) {
            Some(f) => {
                for e in name_entries(base) {
                    if f.bloom.contains_hash(&keyed_hash(&f.key, &e)) {
                        continue;
                    }
                    if f.inserted >= f.capacity {
                        self.overflowed = true;
                        return;
                    }
                    f.insert(&e);
                }
            }
            None => self.overflowed = true,
        }
    }
}

/// Whether the filters must be rebuilt: `removed` chunks removed and `changes` chunks
/// changed since the last build, `total` chunks in the index.
pub fn rebuild_due(f: &Filters, removed: i64, changes: i64, total: i64) -> bool {
    let threshold = ((total as f64 * REBUILD_REMOVED_FRACTION).ceil() as i64).max(REBUILD_MIN_REMOVED);
    f.overflowed || removed >= threshold || (changes > 0 && f.built_at.elapsed() >= REBUILD_MAX_AGE)
}

/// Clusters a band of `n` chunks should have.
pub fn target_k(n: i64) -> usize {
    (n / CHUNKS_PER_CLUSTER).clamp(1, MAX_CODEBOOK_K as i64) as usize
}

/// Whether a band of `n` chunks with `k` codebook clusters, clustered when it had
/// `clustered_n` chunks, should be re-clustered.
pub fn recluster_due(n: i64, k: usize, clustered_n: Option<i64>) -> bool {
    let want = target_k(n);
    match clustered_n {
        None => want > 1,
        Some(c) => {
            let drift = (n - c).abs() as f64 / (c.max(1) as f64);
            want != k.max(1) && drift >= RECLUSTER_DRIFT
        }
    }
}

/// The centroids a band exports: every cluster of at least [`MIN_CLUSTER_CHUNKS`] (the
/// largest first, at most [`MAX_CENTROIDS`]), and the rest pooled into one more when the
/// pool is large enough. `(sums, chunks averaged)`.
pub fn export_clusters(band: &[BandSums]) -> Vec<BandSums> {
    let mut big: Vec<&BandSums> = band.iter().filter(|s| s.n >= MIN_CLUSTER_CHUNKS).collect();
    big.sort_by(|a, b| b.n.cmp(&a.n).then(a.cluster_id.cmp(&b.cluster_id)));
    let room = if big.len() > MAX_CENTROIDS { MAX_CENTROIDS - 1 } else { MAX_CENTROIDS };
    big.truncate(room);
    let mut out: Vec<BandSums> = big.iter().map(|s| (*s).clone()).collect();
    let kept_ids: BTreeSet<i64> = big.iter().map(|s| s.cluster_id).collect();
    let rest: Vec<BandSums> = band.iter().filter(|s| !kept_ids.contains(&s.cluster_id)).cloned().collect();
    if let Some(pool) = BandSums::merge(&rest) {
        if pool.n >= MIN_CLUSTER_CHUNKS {
            out.push(pool);
        }
    }
    out
}

/// Recluster every band that is due. Returns the bands re-clustered.
pub fn maintain_clusters(idx: &index::Index) -> Result<Vec<u8>, String> {
    let sums = idx.reader().and_then(|r| r.band_sums()).map_err(|e| e.to_string())?;
    let mut per_band: BTreeMap<u8, (i64, usize)> = BTreeMap::new();
    for s in &sums {
        let e = per_band.entry(s.band).or_default();
        e.0 += s.n;
        e.1 += 1;
    }
    let mut done = Vec::new();
    for (band, (n, rows)) in per_band {
        let (k, clustered) = {
            let r = idx.reader().map_err(|e| e.to_string())?;
            let k = r.codebook(band).map_err(|e| e.to_string())?.len();
            (if k == 0 { rows.min(1) } else { k }, r.clustered_n(band).map_err(|e| e.to_string())?)
        };
        if recluster_due(n, k, clustered) {
            idx.recluster(band, target_k(n), u64::from(band) + 1).map_err(|e| e.to_string())?;
            done.push(band);
        }
    }
    Ok(done)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capacity_matches_sizing() {
        let cap = capacity_for_bits(MAX_TERM_FILTER_BITS);
        assert!(Bloom::with_capacity(cap, TARGET_FPR).bit_count() <= MAX_TERM_FILTER_BITS + 8);
        let (b, planned) = sized(10 * cap, MAX_TERM_FILTER_BITS);
        assert!(b.bit_count() <= MAX_TERM_FILTER_BITS);
        assert!(planned <= cap);
        let (b, _) = sized(10 * capacity_for_bits(MAX_NAME_FILTER_BITS), MAX_NAME_FILTER_BITS);
        assert!(b.bit_count() <= MAX_NAME_FILTER_BITS);
    }

    #[test]
    fn over_cap_drops_most_common_first() {
        let key = [3u8; 32];
        let labels = |_: u8| ("A".to_string(), "AZ".to_string());
        let cap = capacity_for_bits(MAX_NAME_FILTER_BITS);
        let mut terms: Vec<(u64, String)> = (0..cap + 100).map(|i| (1, format!("rare_{i}"))).collect();
        terms.push((200, "common_term".into()));
        let f = fill(&key, FilterKind::Names, &labels, 0, terms, MAX_NAME_FILTER_BITS);
        assert_eq!(f.dropped, 101);
        assert_eq!(f.inserted, cap);
        assert!(f.bloom.bit_count() <= MAX_NAME_FILTER_BITS);
        let mut t = vec![(9, "c".to_string()), (1, "a".to_string()), (5, "b".to_string())];
        assert_eq!(keep_rarest(&mut t, 2, &key), 1);
        assert_eq!(t.iter().map(|x| x.1.as_str()).collect::<Vec<_>>(), vec!["a", "b"]);
    }

    #[test]
    fn k_policy() {
        assert_eq!(target_k(10), 1);
        assert_eq!(target_k(200), 4);
        assert_eq!(target_k(500), MAX_CODEBOOK_K);
        assert_eq!(target_k(100_000), MAX_CODEBOOK_K);
        assert!(recluster_due(500, 1, None));
        assert!(!recluster_due(30, 1, None));
        assert!(!recluster_due(520, 10, Some(500)));
        assert!(recluster_due(1000, 10, Some(500)));
    }
}
