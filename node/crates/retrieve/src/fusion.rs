//! Fusion of the keyword and dense lanes (RFC 0002 §7), and the exact tier.
//!
//! Both lanes return distinct texts (a text shared by several files is one
//! candidate, seen through the oldest chunk the caller may read), so
//! candidates are keyed by `text_id`. Two methods are implemented; the
//! default is chosen by the measurement in the README.
//!
//! - [`Fusion::Rrf`]: reciprocal-rank fusion, `sum 1 / (k + rank)`.
//! - [`Fusion::Weighted`]: each lane's scores min-max normalised over the
//!   lane's own candidate list, then `w * keyword + (1 - w) * dense`; a
//!   candidate missing from a lane gets 0 there.
//!
//! After fusion, candidates matched by the exact lane are placed by an
//! [`ExactPolicy`] (default [`ExactPolicy::Lift`]: never below a candidate
//! with weaker keyword evidence; see README, "Exact identifiers and
//! phrases"). Order is total and deterministic: fused score, then `text_id`,
//! then the policy's stable reordering.

use serde::Serialize;
use std::collections::BTreeMap;

/// One lane hit: a distinct text, the chunk it is visible through, and the
/// lane's raw score (BM25, or cosine).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LaneHit {
    /// The distinct text.
    pub text_id: i64,
    /// The chunk the caller sees it through.
    pub chunk_id: i64,
    /// The lane's raw score.
    pub score: f64,
}

impl From<index::KeywordHit> for LaneHit {
    fn from(h: index::KeywordHit) -> Self {
        LaneHit { text_id: h.text_id, chunk_id: h.chunk_id, score: h.score }
    }
}

impl From<index::VectorHit> for LaneHit {
    fn from(h: index::VectorHit) -> Self {
        LaneHit { text_id: h.text_id, chunk_id: h.chunk_id, score: h.score as f64 }
    }
}

/// How the exact lane matched a candidate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ExactKind {
    /// Every identifier-like question term occurs in the chunk.
    Identifier,
    /// A quoted phrase occurs in the chunk, word for word (verified against
    /// the chunk text; in probe mode only all of its words, unverified).
    Phrase,
}

/// How exact-lane matches are placed in the fused order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ExactPolicy {
    /// Recorded on the candidate, no reordering.
    Off,
    /// An exact match is never below a candidate with weaker keyword
    /// evidence (lower BM25, or a dense-only hit). The shipped default: it is
    /// what "not outranked by loosely related dense hits" requires, at a
    /// small ranking cost on a public judged set (README).
    Lift,
    /// Every exact match above every other candidate. Ranks worse than `Lift`
    /// on a public judged set where gene and protein names are identifier-like
    /// and shared by many abstracts.
    Tier,
}

/// The fusion method.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Fusion {
    /// Reciprocal-rank fusion with smoothing constant `k` (60 is standard).
    Rrf {
        /// Smoothing constant.
        k: f64,
    },
    /// Min-max normalised scores, `keyword * kw + (1 - keyword) * dense`.
    Weighted {
        /// Weight of the keyword lane, in [0, 1].
        keyword: f64,
    },
}

/// A fused candidate.
#[derive(Debug, Clone, PartialEq)]
pub struct Candidate {
    /// The distinct text.
    pub text_id: i64,
    /// The chunk the caller sees it through.
    pub chunk_id: i64,
    /// Rank (1-based) and raw BM25 score in the keyword lane.
    pub keyword: Option<(u32, f64)>,
    /// Rank (1-based) and cosine in the dense lane.
    pub dense: Option<(u32, f64)>,
    /// How the exact lane matched it.
    pub exact: Option<ExactKind>,
    /// The fusion score (not comparable across methods or queries).
    pub fused: f64,
}

fn min_max(hits: &[LaneHit]) -> (f64, f64) {
    let mut lo = f64::INFINITY;
    let mut hi = f64::NEG_INFINITY;
    for h in hits {
        lo = lo.min(h.score);
        hi = hi.max(h.score);
    }
    (lo, hi)
}

fn normalised(score: f64, (lo, hi): (f64, f64)) -> f64 {
    if hi > lo {
        (score - lo) / (hi - lo)
    } else {
        1.0
    }
}

/// Fuses the lanes. `keyword` and `dense` are best first; either may be
/// empty. `exact` maps text ids to how they matched exactly, with the chunk
/// they are visible through; exact matches absent from both lanes are added.
/// `rank_keyword` / `rank_dense` say whether a lane takes part in the
/// ranking: a lane that does not is still recorded on each candidate (its
/// rank and score feed the floor), it just adds nothing to `fused`.
pub fn fuse(
    keyword: &[LaneHit],
    dense: &[LaneHit],
    exact: &BTreeMap<i64, (i64, ExactKind)>,
    method: Fusion,
    rank_keyword: bool,
    rank_dense: bool,
    policy: ExactPolicy,
) -> Vec<Candidate> {
    let mut by_text: BTreeMap<i64, Candidate> = BTreeMap::new();
    let lanes = [(keyword, rank_keyword, min_max(keyword), true), (dense, rank_dense, min_max(dense), false)];
    for (hits, ranks, norm, is_kw) in lanes {
        for (i, h) in hits.iter().enumerate() {
            let c = by_text.entry(h.text_id).or_insert_with(|| Candidate {
                text_id: h.text_id,
                chunk_id: h.chunk_id,
                keyword: None,
                dense: None,
                exact: None,
                fused: 0.0,
            });
            let slot = if is_kw { &mut c.keyword } else { &mut c.dense };
            if slot.is_some() {
                // A lane lists each text once; ignore a repeat.
                continue;
            }
            let rank = i as u32 + 1;
            *slot = Some((rank, h.score));
            if ranks {
                c.fused += match method {
                    Fusion::Rrf { k } => 1.0 / (k + rank as f64),
                    Fusion::Weighted { keyword: w } => (if is_kw { w } else { 1.0 - w }) * normalised(h.score, norm),
                };
            }
        }
    }
    for (&text_id, &(chunk_id, kind)) in exact {
        let c = by_text.entry(text_id).or_insert_with(|| Candidate {
            text_id,
            chunk_id,
            keyword: None,
            dense: None,
            exact: None,
            fused: 0.0,
        });
        c.exact = Some(c.exact.map_or(kind, |k| k.max(kind)));
    }
    let mut out: Vec<Candidate> = by_text
        .into_values()
        .filter(|c| c.exact.is_some() || (rank_keyword && c.keyword.is_some()) || (rank_dense && c.dense.is_some()))
        .collect();
    out.sort_by(|a, b| b.fused.total_cmp(&a.fused).then(a.text_id.cmp(&b.text_id)));
    match policy {
        ExactPolicy::Off => out,
        ExactPolicy::Tier => {
            // Stable: fused order within each tier.
            out.sort_by_key(|c| c.exact.is_none());
            out
        }
        ExactPolicy::Lift => lift(out),
    }
}

/// BM25 of a candidate, `-inf` when the keyword lane did not list it.
fn kw_score(c: &Candidate) -> f64 {
    c.keyword.map_or(f64::NEG_INFINITY, |k| k.1)
}

/// [`ExactPolicy::Lift`] on a list in fused order: each exact match is
/// placed just above the first candidate (not itself exact) with weaker
/// keyword evidence: a dense-only hit, or a lower BM25. No dense-only hit is
/// therefore above an exact match. Exact matches keep their fused order among
/// themselves; everything else keeps its fused order.
fn lift(fused: Vec<Candidate>) -> Vec<Candidate> {
    let mut out: Vec<Candidate> = Vec::with_capacity(fused.len());
    let mut floor = 0; // position after the last exact match placed
    for c in fused {
        if c.exact.is_none() {
            out.push(c);
            continue;
        }
        let s = kw_score(&c);
        let mut at = out.len();
        if let Some(j) = out[floor..].iter().position(|o| o.exact.is_none() && (o.keyword.is_none() || kw_score(o) < s))
        {
            at = floor + j;
        }
        out.insert(at, c);
        floor = at + 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hits(v: &[(i64, f64)]) -> Vec<LaneHit> {
        v.iter().map(|&(t, s)| LaneHit { text_id: t, chunk_id: t * 10, score: s }).collect()
    }

    #[test]
    fn rrf_prefers_agreement() {
        let kw = hits(&[(1, 9.0), (2, 8.0), (3, 7.0)]);
        let de = hits(&[(4, 0.9), (2, 0.8), (5, 0.7)]);
        let out = fuse(&kw, &de, &BTreeMap::new(), Fusion::Rrf { k: 60.0 }, true, true, ExactPolicy::Tier);
        assert_eq!(out[0].text_id, 2);
        assert_eq!(out[0].keyword, Some((2, 8.0)));
        assert_eq!(out[0].dense, Some((2, 0.8)));
        assert_eq!(out.len(), 5);
    }

    #[test]
    fn weighted_uses_normalised_scores() {
        let kw = hits(&[(1, 10.0), (2, 1.0)]);
        let de = hits(&[(2, 0.9), (1, 0.1)]);
        let out = fuse(&kw, &de, &BTreeMap::new(), Fusion::Weighted { keyword: 0.7 }, true, true, ExactPolicy::Tier);
        assert_eq!(out[0].text_id, 1);
        assert!((out[0].fused - 0.7).abs() < 1e-9);
        assert!((out[1].fused - 0.3).abs() < 1e-9);
    }

    #[test]
    fn exact_tier_outranks_everything() {
        let kw = hits(&[(1, 10.0), (2, 9.0)]);
        let de = hits(&[(1, 0.9), (3, 0.8)]);
        let mut ex = BTreeMap::new();
        ex.insert(9, (90, ExactKind::Phrase));
        ex.insert(3, (30, ExactKind::Identifier));
        let out = fuse(&kw, &de, &ex, Fusion::Rrf { k: 60.0 }, true, true, ExactPolicy::Tier);
        let ids: Vec<i64> = out.iter().map(|c| c.text_id).collect();
        assert_eq!(ids, vec![3, 9, 1, 2]);
        let off = fuse(&kw, &de, &ex, Fusion::Rrf { k: 60.0 }, true, true, ExactPolicy::Off);
        let ids: Vec<i64> = off.iter().map(|c| c.text_id).collect();
        assert_eq!(ids, vec![1, 2, 3, 9]);
    }

    #[test]
    fn lift_passes_only_weaker_evidence() {
        // Fused order: 1 (kw 10, dense), 2 (dense only), 3 (kw 9), 4 (exact, kw 5).
        let kw = hits(&[(1, 10.0), (3, 9.0), (4, 5.0)]);
        let de = hits(&[(1, 0.9), (2, 0.85), (5, 0.1)]);
        let mut ex = BTreeMap::new();
        ex.insert(4, (40, ExactKind::Identifier));
        let fused = fuse(&kw, &de, &ex, Fusion::Rrf { k: 60.0 }, true, true, ExactPolicy::Off);
        let ids: Vec<i64> = fused.iter().map(|c| c.text_id).collect();
        assert_eq!(ids, vec![1, 2, 3, 4, 5]);
        let lifted = fuse(&kw, &de, &ex, Fusion::Rrf { k: 60.0 }, true, true, ExactPolicy::Lift);
        let ids: Vec<i64> = lifted.iter().map(|c| c.text_id).collect();
        // 4 passes the dense-only 2 but not 1 or 3, which have more keyword evidence.
        assert_eq!(ids, vec![1, 4, 2, 3, 5]);
        // An exact match found by no lane goes above the first dense-only hit.
        let mut ex = BTreeMap::new();
        ex.insert(9, (90, ExactKind::Phrase));
        let l = fuse(&kw, &de, &ex, Fusion::Rrf { k: 60.0 }, true, true, ExactPolicy::Lift);
        let ids: Vec<i64> = l.iter().map(|c| c.text_id).collect();
        assert_eq!(ids, vec![1, 9, 2, 3, 4, 5]);
    }

    #[test]
    fn deterministic_ties_and_non_ranking_lane() {
        let kw = hits(&[(5, 1.0), (4, 1.0)]);
        let de = hits(&[(7, 0.5)]);
        let a = fuse(&kw, &de, &BTreeMap::new(), Fusion::Rrf { k: 60.0 }, true, false, ExactPolicy::Lift);
        let b = fuse(&kw, &de, &BTreeMap::new(), Fusion::Rrf { k: 60.0 }, true, false, ExactPolicy::Lift);
        assert_eq!(a, b);
        // The dense-only candidate does not rank when the dense lane does not.
        assert!(a.iter().all(|c| c.text_id != 7));
        // Equal RRF contributions differ by rank, so 5 (rank 1) is first.
        assert_eq!(a[0].text_id, 5);
    }
}
