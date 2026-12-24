//! `node_stats` and `node_profile` from what the index already keeps
//! ([`relay::egress::ProfileSource`]).
//!
//! - Stats: indexed files counted by type per band of their lowest level, cut into at most
//!   eight quantile bands of the node's distinct levels (`relay/stats.py`).
//! - Profile: one centroid per routing band, from the index's per-band sign-bit sums
//!   (`Reader::band_sums`, kept exact in every file's transaction). A band with fewer than
//!   [`MIN_CLUSTER_CHUNKS`] chunks is not sent, as in Python. One centroid per band, not
//!   k-means: the index has one cluster per band (index README).
//! - Profile v3 (only on a connection that received a `routing_key`): several centroids per
//!   band from the index's codebook clusters, and two keyed Bloom filters per band ([`crate::routing`]),
//!   cached in [`crate::routing_state::RoutingState`].
//! - Band bounds in both versions are the chunks' actual lowest and highest level.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::Arc;

use base64::Engine;
use index::BandSums;
use relay::clearance::Clearance;
use relay::egress::{ProfileRequest, ProfileSource};
use relay::frames::{
    is_file_type, NodeProfile, NodeStats, ProfileBand, StatsBand, MAX_STATS_BANDS, MAX_STATS_FILE_TYPES,
};
use relay::routing::{BloomFilterFrame, CentroidV3, NodeProfileV3, ProfileBandV3, ProfileFrame};

use crate::levels::{from_index, to_index};
use crate::node::Node;
use crate::paths::key_of;
use crate::routing;

/// A band's centroid is sent only when it averages at least this many chunks.
pub const MIN_CLUSTER_CHUNKS: i64 = 20;

/// The node's profile source.
pub struct Profile {
    node: Arc<Node>,
}

impl Profile {
    /// Over `node`.
    pub fn new(node: Arc<Node>) -> Profile {
        Profile { node }
    }
}

fn file_type(rel: &str) -> String {
    let ext = Path::new(rel).extension().and_then(|e| e.to_str()).map(|e| format!(".{}", e.to_ascii_lowercase()));
    match ext {
        Some(e) if is_file_type(&e) => e,
        _ => "other".into(),
    }
}

fn capped(counts: BTreeMap<String, u64>) -> BTreeMap<String, u64> {
    if counts.len() <= MAX_STATS_FILE_TYPES {
        return counts;
    }
    let mut v: Vec<(String, u64)> = counts.into_iter().collect();
    v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    let mut kept: BTreeMap<String, u64> = v.iter().take(MAX_STATS_FILE_TYPES - 1).cloned().collect();
    let rest: u64 = v.iter().skip(MAX_STATS_FILE_TYPES - 1).map(|(_, n)| n).sum();
    *kept.entry("other".into()).or_default() += rest;
    kept
}

/// `(level, type)` pairs cut into at most eight bands of about equal size (`stats.bands`).
pub fn bands(files: impl IntoIterator<Item = (Clearance, String)>) -> Vec<StatsBand> {
    let mut by_level: BTreeMap<Clearance, BTreeMap<String, u64>> = BTreeMap::new();
    for (l, t) in files {
        *by_level.entry(l).or_default().entry(t).or_default() += 1;
    }
    let total: u64 = by_level.values().map(|c| c.values().sum::<u64>()).sum();
    let mut out = Vec::new();
    let mut lo: Option<Clearance> = None;
    let mut counts: BTreeMap<String, u64> = BTreeMap::new();
    let mut seen = 0u64;
    let n = by_level.len();
    for (i, (level, c)) in by_level.into_iter().enumerate() {
        lo = lo.or(Some(level));
        seen += c.values().sum::<u64>();
        for (t, k) in c {
            *counts.entry(t).or_default() += k;
        }
        let last = i == n - 1;
        if last || (out.len() < MAX_STATS_BANDS - 1 && seen * MAX_STATS_BANDS as u64 >= total * (out.len() as u64 + 1))
        {
            out.push(StatsBand { lo: lo.unwrap_or(level), hi: level, files: capped(std::mem::take(&mut counts)) });
            lo = None;
        }
    }
    out
}

/// A unit vector as int8 in base64url without padding (`profile.encode`).
pub fn encode(v: &[f32]) -> String {
    let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt().max(1e-12);
    let raw: Vec<u8> = v.iter().map(|x| ((x / norm) * 127.0).round().clamp(-127.0, 127.0) as i8 as u8).collect();
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw)
}

impl ProfileSource for Profile {
    fn stats(&self) -> Result<NodeStats, String> {
        let reader = self.node.index.reader().map_err(|e| e.to_string())?;
        let mut roots: HashMap<i64, Option<String>> = HashMap::new();
        let mut pairs = Vec::new();
        let mut after = 0;
        loop {
            let page = reader.ledger_page(Some(index::Status::Indexed), after, 1000).map_err(|e| e.to_string())?;
            let Some(last) = page.last().map(|f| f.file_id) else { break };
            for f in page {
                let root =
                    roots.entry(f.source_id).or_insert_with(|| reader.source_root(f.source_id).ok().flatten()).clone();
                let Some(root) = root else { continue };
                // Levels from the live rules, so a raised level counts at once.
                let level = self.node.rules.for_file(&key_of(&Path::new(&root).join(&f.rel_path))).lowest();
                pairs.push((level, file_type(&f.rel_path)));
            }
            after = last;
        }
        Ok(NodeStats { v: Default::default(), kind: Default::default(), bands: bands(pairs) })
    }

    fn profile(&self, req: &ProfileRequest) -> Result<Option<ProfileFrame>, String> {
        let reader = self.node.index.reader().map_err(|e| e.to_string())?;
        // Each band's bounds are its chunks' actual lowest and highest level: with the
        // tier's nominal range an asker inside the tier could never read the band.
        let bounds: BTreeMap<u8, (Clearance, Clearance)> = reader
            .band_levels()
            .map_err(|e| e.to_string())?
            .into_iter()
            .map(|b| (b.band, (from_index(b.min_level), from_index(b.max_level))))
            .collect();
        let sums = reader.band_sums().map_err(|e| e.to_string())?;
        let mut per_band: BTreeMap<u8, Vec<BandSums>> = BTreeMap::new();
        for s in sums {
            per_band.entry(s.band).or_default().push(s);
        }
        let dims = self.node.dims;
        let centroid = |s: &BandSums| {
            let mut c = s.centroid();
            c.truncate(dims);
            encode(&c)
        };
        let model = self.node.identity.id.clone();
        let Some(routing_cfg) = &req.routing else {
            let mut bands = Vec::new();
            for (band, parts) in &per_band {
                let (Some(&(lo, hi)), Some(total)) = (bounds.get(band), BandSums::merge(parts)) else { continue };
                if total.n >= MIN_CLUSTER_CHUNKS {
                    bands.push(ProfileBand { lo, hi, centroids: vec![centroid(&total)] });
                }
            }
            if bands.is_empty() {
                return Ok(None);
            }
            bands.sort_by_key(|b| to_index(b.lo));
            return Ok(Some(ProfileFrame::V2(NodeProfile::new(model, dims as i64, bands))));
        };

        let mut bands: Vec<ProfileBandV3> = Vec::new();
        let mut build = |filters: Option<&routing::Filters>| -> Result<(), String> {
            for (band, &(lo, hi)) in &bounds {
                let centroids: Vec<CentroidV3> = per_band
                    .get(band)
                    .map(|parts| routing::export_clusters(parts))
                    .unwrap_or_default()
                    .iter()
                    .map(|s| CentroidV3 { c: centroid(s), n: s.n })
                    .collect();
                let frame = |f: &routing::BandFilter| {
                    BloomFilterFrame::from_bloom(
                        &f.bloom,
                        &filters.map(|x| x.key_id.clone()).unwrap_or_default(),
                        filters.map_or(1, |x| x.tokenizer_version),
                    )
                };
                let (terms, names) = match filters.and_then(|f| f.bands.get(band)) {
                    Some(bf) => (bf.terms.as_ref().map(frame), bf.names.as_ref().map(frame)),
                    None => (None, None),
                };
                if centroids.is_empty() && terms.is_none() && names.is_none() {
                    continue;
                }
                bands.push(ProfileBandV3 { lo, hi, centroids, terms, names });
            }
            Ok(())
        };
        if req.bloom {
            self.node
                .routing
                .with_filters(&self.node.index, &routing_cfg.key_id, &routing_cfg.key, |f, _| build(Some(f)))??;
        } else {
            build(None)?;
        }
        if bands.is_empty() {
            return Ok(None);
        }
        bands.sort_by_key(|b| to_index(b.lo));
        let frame = NodeProfileV3::new(model, dims as i64, bands);
        frame.check().map_err(|e| e.0)?;
        Ok(Some(ProfileFrame::V3(frame)))
    }

    fn profile_model(&self) -> Option<(String, i64)> {
        Some((self.node.identity.id.clone(), self.node.dims as i64))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn bands_are_quantiles_and_never_split_a_level() {
        let c = |s: &str| Clearance::parse(s).unwrap();
        let files = vec![(c("A"), ".txt".to_string()), (c("A"), ".md".to_string()), (c("C"), ".pdf".to_string())];
        let b = bands(files);
        assert!(b.len() <= 2);
        assert_eq!(b.first().unwrap().lo, c("A"));
        assert_eq!(b.last().unwrap().hi, c("C"));
        assert_eq!(file_type("x/y.TXT"), ".txt");
        assert_eq!(file_type("Makefile"), "other");
        assert_eq!(encode(&[1.0, 0.0]).len(), 3);
    }
}
