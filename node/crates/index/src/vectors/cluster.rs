//! Several clusters per band from a per-band codebook (§9.2).
//!
//! `codebook (band, cluster_id, center)` holds up to a few centers per band,
//! one i8 per dimension. There is no per-chunk column: a chunk's cluster is
//! [`assign`] applied to its stored sign code and its band's codebook, a pure
//! function. A band with no codebook rows has the single cluster 0.
//!
//! # Why the sums stay exact
//!
//! `clusters (band, cluster_id, n, sum)` counts, per cluster, the chunks
//! assigned to it and how many have each sign bit set. An insert adds a
//! chunk's code to the cluster `assign` returns; a delete subtracts it from
//! the cluster `assign` returns for the same code and the same band. As long
//! as the codebook did not change in between, that is the cluster the insert
//! used, so every delta is undone exactly (integers, no drift). The codebook
//! changes only in [`Index::recluster`], which in the same write transaction
//! replaces the band's rows and recomputes the band's sums from scratch by
//! assigning every chunk of the band with the new codebook. No file
//! transaction can run between the two, so no delta is ever applied under one
//! codebook and undone under another. Duplicate texts count once per chunk,
//! as the sums always did.

use crate::error::{Error, Result};
use crate::schema::{self, key};
use crate::store::{Index, Reader};
use crate::vectors::VectorStore;
use rusqlite::{params, Connection};

/// Maximum codes k-means trains on; more are sampled with a fixed stride.
const TRAIN_MAX: usize = 20_000;
/// Most k-means iterations.
const MAX_ITER: usize = 25;

/// The cluster of a sign code: the center with the highest score, the score
/// being the sum over dimensions of `center[j]` times +1 if bit `j` of the
/// code is set, else -1 (bit `j` is bit `j % 8` of byte `j / 8`, as
/// [`sign_code`](crate::vectors::sign_code) writes it). Ties go to the
/// lowest cluster id. With no centers the cluster is 0.
pub fn assign(code: &[u8], centers: &[(i64, Vec<i8>)]) -> i64 {
    let mut best: Option<(i32, i64)> = None;
    for (id, c) in centers {
        let s = score(code, c);
        best = match best {
            Some((bs, bid)) if bs > s || (bs == s && bid <= *id) => Some((bs, bid)),
            _ => Some((s, *id)),
        };
    }
    best.map_or(0, |b| b.1)
}

fn score(code: &[u8], center: &[i8]) -> i32 {
    let mut s = 0i32;
    for (j, &c) in center.iter().enumerate() {
        let bit = (code[j / 8] >> (j % 8)) & 1;
        s += c as i32 * (bit as i32 * 2 - 1);
    }
    s
}

pub(crate) fn load_codebook(conn: &Connection, band: u8) -> Result<Vec<(i64, Vec<i8>)>> {
    let mut s = conn.prepare_cached("SELECT cluster_id, center FROM codebook WHERE band = ?1 ORDER BY cluster_id")?;
    let rows = s.query_map([band], |r| {
        let id: i64 = r.get(0)?;
        let b: Vec<u8> = r.get(1)?;
        Ok((id, b.into_iter().map(|x| x as i8).collect()))
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// What [`Index::recluster`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recluster {
    pub band: u8,
    /// Clusters in the band's new codebook; 0 if the codebook was removed
    /// (k <= 1 or fewer than 2k chunks), leaving the single cluster 0.
    pub k: usize,
    /// Chunks of the band counted when the sums were recomputed.
    pub chunks: usize,
    /// k-means iterations run.
    pub iterations: usize,
    /// Whether the codebook differs from the one before.
    pub changed: bool,
}

fn splitmix(s: &mut u64) -> u64 {
    *s = s.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *s;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

fn hamming(a: &[u8], b: &[u8]) -> u64 {
    a.iter().zip(b).map(|(x, y)| (x ^ y).count_ones() as u64).sum()
}

fn code_center(code: &[u8], dim: usize) -> Vec<i8> {
    (0..dim).map(|j| if (code[j / 8] >> (j % 8)) & 1 == 1 { 127 } else { -127 }).collect()
}

/// Spherical k-means on ±1 vectors, assigning with the integer [`assign`]
/// on the quantised centers. Returns the centers and the iterations run.
fn kmeans(codes: &[&[u8]], dim: usize, k: usize, seed: u64) -> (Vec<(i64, Vec<i8>)>, usize) {
    let mut rng = seed ^ 0xA5A5_5A5A_1234_5678;
    // k-means++ on Hamming distance.
    let mut chosen: Vec<usize> = vec![(splitmix(&mut rng) % codes.len() as u64) as usize];
    let mut dist: Vec<u64> = codes.iter().map(|c| hamming(c, codes[chosen[0]])).collect();
    while chosen.len() < k {
        let w: Vec<u64> = dist.iter().map(|d| d * d).collect();
        let total: u64 = w.iter().sum();
        let pick = if total == 0 {
            (0..codes.len()).find(|i| !chosen.contains(i)).unwrap_or(0)
        } else {
            let mut r = splitmix(&mut rng) % total;
            let mut p = 0;
            for (i, &x) in w.iter().enumerate() {
                if r < x {
                    p = i;
                    break;
                }
                r -= x;
            }
            p
        };
        chosen.push(pick);
        for (d, c) in dist.iter_mut().zip(codes) {
            *d = (*d).min(hamming(c, codes[pick]));
        }
    }
    let mut centers: Vec<(i64, Vec<i8>)> =
        chosen.iter().enumerate().map(|(i, &c)| (i as i64, code_center(codes[c], dim))).collect();
    let mut asg: Vec<i64> = codes.iter().map(|c| assign(c, &centers)).collect();
    let mut iters = 0;
    while iters < MAX_ITER {
        iters += 1;
        // New centers: mean of the members' ±1 vectors.
        let mut count = vec![0i64; k];
        let mut ones = vec![vec![0i64; dim]; k];
        for (c, &a) in codes.iter().zip(&asg) {
            count[a as usize] += 1;
            for j in 0..dim {
                ones[a as usize][j] += ((c[j / 8] >> (j % 8)) & 1) as i64;
            }
        }
        let mut used: Vec<usize> = Vec::new();
        for i in 0..k {
            if count[i] == 0 {
                // Re-seed from the code that scores lowest against its center.
                let mut worst: Option<(i32, usize)> = None;
                for (idx, (c, &a)) in codes.iter().zip(&asg).enumerate() {
                    if used.contains(&idx) || count[a as usize] <= 1 {
                        continue;
                    }
                    let s = score(c, &centers[a as usize].1);
                    if worst.is_none_or(|w| s < w.0) {
                        worst = Some((s, idx));
                    }
                }
                if let Some((_, idx)) = worst {
                    used.push(idx);
                    centers[i].1 = code_center(codes[idx], dim);
                }
                continue;
            }
            let n = count[i];
            let mean: Vec<i64> = ones[i].iter().map(|&o| 2 * o - n).collect(); // n * mean
            let max = mean.iter().map(|m| m.abs()).max().unwrap_or(0);
            centers[i].1 = if max == 0 {
                vec![0; dim]
            } else {
                mean.iter().map(|&m| ((m as f64 * 127.0 / max as f64).round()).clamp(-127.0, 127.0) as i8).collect()
            };
        }
        let next: Vec<i64> = codes.iter().map(|c| assign(c, &centers)).collect();
        let changed = next != asg;
        asg = next;
        if !changed {
            break;
        }
    }
    (centers, iters)
}

impl Reader<'_> {
    /// The band's codebook, `(cluster_id, center)` by id; empty when the band
    /// has a single cluster 0.
    pub fn codebook(&self, band: u8) -> Result<Vec<(i64, Vec<i8>)>> {
        self.vstore()?;
        load_codebook(self, band)
    }

    /// Chunks of the band when it was last reclustered, if ever.
    pub fn clustered_n(&self, band: u8) -> Result<Option<i64>> {
        self.vstore()?;
        schema::get_meta(self, &key::clustered_n(band))
    }

    /// Every chunk with its band, level and sign code, from one snapshot
    /// (one call per chunk, even when chunks share a text).
    pub fn chunk_codes(&self, mut f: impl FnMut(i64, u8, i64, &[u8])) -> Result<()> {
        let vs = self.vstore()?;
        self.snapshot(|c| {
            let mut s = c.prepare(
                "SELECT c.chunk_id, c.band, c.level, t.slot FROM chunks c
                 JOIN texts t USING (text_id) ORDER BY c.chunk_id",
            )?;
            let mut rows = s.query([])?;
            while let Some(r) = rows.next()? {
                let code = vs.bits_of(r.get::<_, i64>(3)? as usize)?;
                f(r.get(0)?, r.get(1)?, r.get(2)?, &code);
            }
            Ok(())
        })
    }
}

/// Sign codes of every chunk of `band` as of `conn`'s state.
fn band_codes(conn: &Connection, vs: &VectorStore, band: u8) -> Result<Vec<Vec<u8>>> {
    let mut s = conn.prepare_cached(
        "SELECT t.slot FROM chunks c JOIN texts t USING (text_id) WHERE c.band = ?1 ORDER BY c.chunk_id",
    )?;
    let mut rows = s.query([band])?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        out.push(vs.bits_of(r.get::<_, i64>(0)? as usize)?);
    }
    Ok(out)
}

impl Index {
    /// Retrains `band`'s codebook with `k` clusters (seeded, deterministic)
    /// and recomputes the band's sums. With `k <= 1` or fewer than `2k`
    /// chunks the codebook is removed and the band has the single cluster 0.
    /// Training reads a snapshot and runs outside the writer; the codebook
    /// swap and the sums recomputation are one write transaction over the
    /// chunks committed at that moment. Records `clustered_n_<band>`.
    pub fn recluster(&self, band: u8, k: usize, seed: u64) -> Result<Recluster> {
        let vs = self.inner.vectors.as_ref().ok_or_else(|| Error::Invalid("this index has no vectors".into()))?;
        let dim = vs.cfg.dim;
        let (trained, iterations) = {
            let r = self.reader()?;
            let codes = r.snapshot(|c| band_codes(c, vs, band))?;
            if k <= 1 || codes.len() < 2 * k {
                (Vec::new(), 0)
            } else {
                let stride = codes.len().div_ceil(TRAIN_MAX);
                let sample: Vec<&[u8]> = codes.iter().step_by(stride).map(|c| &c[..]).collect();
                kmeans(&sample, dim, k, seed)
            }
        };
        self.writer().transaction(|t| {
            let c = t.conn();
            let before = load_codebook(c, band)?;
            let codes = band_codes(c, vs, band)?;
            c.prepare_cached("DELETE FROM codebook WHERE band = ?1")?.execute([band])?;
            for (id, center) in &trained {
                let blob: Vec<u8> = center.iter().map(|&x| x as u8).collect();
                c.prepare_cached("INSERT INTO codebook (band, cluster_id, center) VALUES (?1, ?2, ?3)")?
                    .execute(params![band, id, blob])?;
            }
            c.prepare_cached("DELETE FROM clusters WHERE band = ?1")?.execute([band])?;
            let mut sums: std::collections::BTreeMap<i64, (i64, Vec<u32>)> = Default::default();
            for code in &codes {
                let e = sums.entry(assign(code, &trained)).or_insert_with(|| (0, vec![0; dim]));
                e.0 += 1;
                for (j, o) in e.1.iter_mut().enumerate() {
                    *o += ((code[j / 8] >> (j % 8)) & 1) as u32;
                }
            }
            for (cl, (n, ones)) in &sums {
                let blob: Vec<u8> = ones.iter().flat_map(|x| x.to_le_bytes()).collect();
                c.prepare_cached("INSERT INTO clusters (band, cluster_id, n, sum) VALUES (?1, ?2, ?3, ?4)")?
                    .execute(params![band, cl, n, blob])?;
            }
            schema::set_meta(c, &key::clustered_n(band), codes.len() as i64)?;
            Ok(Recluster { band, k: trained.len(), chunks: codes.len(), iterations, changed: before != trained })
        })
    }
}
