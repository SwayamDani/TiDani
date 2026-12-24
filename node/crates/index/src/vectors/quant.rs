//! Quantisation and scoring kernels (RFC 0002 §3.3). Pure functions over
//! byte slices: the store, the tests and the benchmark all call these, so
//! what is measured is what ships.
//!
//! - **Sign-bit code**: bit `k` of byte `j` is 1 when dimension `8j + k` of
//!   the vector is positive. `dim / 8` bytes.
//! - **Asymmetric score**: the query stays in float32 and is scored against
//!   the signs, `Σ q_i · (bit_i ? +1 : -1)`, through one 256-entry table per
//!   code byte ([`BitQuery`], entries rounded to `i16`). Divided by
//!   `‖q‖·√dim` it is the cosine between the query and the code's ±1 vector.
//! - **Hamming**: bit-to-bit, the query reduced to its own signs. Measured
//!   for comparison only; the store never uses it.
//! - **int8 tier**: the vector projected by a fixed, seeded orthonormal
//!   matrix to a few dimensions, normalised, scaled so its largest component
//!   is ±127 and rounded. Scored as the cosine between the projected float
//!   query and the int8 vector.

/// Sign-bit code of `v` into `out` (`v.len() / 8` bytes).
pub fn sign_code(v: &[f32], out: &mut [u8]) {
    debug_assert_eq!(v.len(), out.len() * 8);
    for (byte, dims) in out.iter_mut().zip(v.as_chunks::<8>().0) {
        let mut b = 0u8;
        for (k, &x) in dims.iter().enumerate() {
            b |= ((x > 0.0) as u8) << k;
        }
        *byte = b;
    }
}

/// Bit-to-bit similarity: dimensions whose signs agree minus those that
/// differ (`dim - 2·hamming`).
pub fn hamming_similarity(a: &[u8], b: &[u8]) -> i32 {
    let mut diff = 0u32;
    for (x, y) in a.as_chunks::<8>().0.iter().zip(b.as_chunks::<8>().0) {
        let x = u64::from_le_bytes([x[0], x[1], x[2], x[3], x[4], x[5], x[6], x[7]]);
        let y = u64::from_le_bytes([y[0], y[1], y[2], y[3], y[4], y[5], y[6], y[7]]);
        diff += (x ^ y).count_ones();
    }
    for (x, y) in a.as_chunks::<8>().1.iter().zip(b.as_chunks::<8>().1) {
        diff += (x ^ y).count_ones();
    }
    (a.len() * 8) as i32 - 2 * diff as i32
}

/// A float32 query prepared for asymmetric scoring against sign-bit codes:
/// for each code byte, the 256 possible partial sums `Σ q_i·±1` over its
/// eight dimensions, rounded to `i16` at a scale where the largest is
/// ±32767. The table is 512 bytes per code byte (24 KiB at 384 dimensions,
/// inside a first-level cache) and the sum is integer, so the order of
/// additions cannot change a score. Rounding moves a score by at most
/// `dim/16` table steps, `dim/16/32767` of the largest partial sum.
pub struct BitQuery {
    lut: Vec<[i16; 256]>,
    /// Raw (integer) score to cosine: `1 / (scale·‖q‖·√dim)`.
    to_cosine: f32,
}

impl BitQuery {
    /// `q.len()` must be a positive multiple of 32.
    pub fn new(q: &[f32]) -> BitQuery {
        assert!(q.len().is_multiple_of(32) && !q.is_empty(), "dimension must be a multiple of 32");
        // Entry b is entry (b without its lowest set bit) with that bit's
        // dimension flipped from -q to +q: one addition per entry.
        let mut exact = vec![[0f32; 256]; q.len() / 8];
        for (t, dims) in exact.iter_mut().zip(q.as_chunks::<8>().0) {
            t[0] = -dims.iter().sum::<f32>();
            for b in 1..256usize {
                let k = b.trailing_zeros() as usize;
                t[b] = t[b & (b - 1)] + 2.0 * dims[k];
            }
        }
        let max = exact.iter().flat_map(|t| t.iter()).fold(0f32, |m, x| m.max(x.abs()));
        let scale = if max > 0.0 { 32767.0 / max } else { 1.0 };
        let lut = exact
            .iter()
            .map(|t| {
                let mut o = [0i16; 256];
                for (o, x) in o.iter_mut().zip(t) {
                    *o = (x * scale).round() as i16;
                }
                o
            })
            .collect();
        let n2: f32 = q.iter().map(|x| x * x).sum();
        let norm = (n2.sqrt() * (q.len() as f32).sqrt()).max(f32::MIN_POSITIVE);
        BitQuery { lut, to_cosine: 1.0 / (scale * norm) }
    }

    /// Bytes per code.
    pub fn code_bytes(&self) -> usize {
        self.lut.len()
    }

    /// Raw asymmetric score of one code, in table units (an integer, exact
    /// in `f32`: at most 32767 per byte). Four accumulators keep the loads
    /// independent.
    #[inline(always)]
    pub fn score_raw(&self, code: &[u8]) -> f32 {
        let mut a = [0i32; 4];
        for (c, t) in code.as_chunks::<4>().0.iter().zip(self.lut.as_chunks::<4>().0) {
            a[0] += t[0][c[0] as usize] as i32;
            a[1] += t[1][c[1] as usize] as i32;
            a[2] += t[2][c[2] as usize] as i32;
            a[3] += t[3][c[3] as usize] as i32;
        }
        (a[0] + a[1] + a[2] + a[3]) as f32
    }

    /// A raw score as the cosine between the query and the code's ±1 vector.
    pub fn cosine(&self, raw: f32) -> f32 {
        raw * self.to_cosine
    }
}

/// Fixed seeded projection for the int8 tier: `dims` orthonormal rows of
/// length `dim`. Built from ±1 entries and Gram-Schmidt only (additions,
/// multiplications, square roots), so every platform derives bit-identical
/// matrices from the same seed and stored codes stay valid across builds.
#[derive(Clone)]
pub struct Projection {
    rows: Vec<f32>,
    dims: usize,
    dim: usize,
}

fn splitmix(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

impl Projection {
    pub fn new(dim: usize, dims: usize, seed: u64) -> Projection {
        assert!(dims <= dim && dims > 0);
        let mut st = seed;
        let mut m: Vec<Vec<f64>> = Vec::with_capacity(dims);
        while m.len() < dims {
            let mut r: Vec<f64> = (0..dim).map(|_| if splitmix(&mut st) >> 63 == 1 { 1.0 } else { -1.0 }).collect();
            // Modified Gram-Schmidt, twice for numerical orthogonality.
            for _ in 0..2 {
                for p in &m {
                    let d: f64 = r.iter().zip(p).map(|(a, b)| a * b).sum();
                    for (a, b) in r.iter_mut().zip(p) {
                        *a -= d * b;
                    }
                }
            }
            let n = r.iter().map(|a| a * a).sum::<f64>().sqrt();
            if n < 1e-6 {
                continue; // dependent draw; take another
            }
            r.iter_mut().for_each(|a| *a /= n);
            m.push(r);
        }
        Projection { rows: m.into_iter().flatten().map(|x| x as f32).collect(), dims, dim }
    }

    /// A projection from given rows (`dims` rows of `dim` values, row
    /// major), such as a matrix shipped with a model. Not used by the store,
    /// whose tier is seeded; for measuring alternatives.
    pub fn from_rows(dim: usize, dims: usize, rows: Vec<f32>) -> Projection {
        assert_eq!(rows.len(), dim * dims);
        Projection { rows, dims, dim }
    }

    pub fn dims(&self) -> usize {
        self.dims
    }

    /// `out = P·v`, normalised to unit length.
    pub fn project(&self, v: &[f32], out: &mut [f32]) {
        debug_assert_eq!(v.len(), self.dim);
        for (o, row) in out.iter_mut().zip(self.rows.chunks_exact(self.dim)) {
            let mut a = [0f32; 4];
            for (x, r) in v.as_chunks::<4>().0.iter().zip(row.as_chunks::<4>().0) {
                a[0] += x[0] * r[0];
                a[1] += x[1] * r[1];
                a[2] += x[2] * r[2];
                a[3] += x[3] * r[3];
            }
            *o = (a[0] + a[1]) + (a[2] + a[3]);
        }
        let n = out.iter().map(|x| x * x).sum::<f32>().sqrt();
        if n > 0.0 {
            out.iter_mut().for_each(|x| *x /= n);
        }
    }

    /// The int8 code of `v`: projected, then scaled so the largest
    /// component is ±127.
    pub fn int8_code(&self, v: &[f32], out: &mut [i8]) {
        let mut y = vec![0f32; self.dims];
        self.project(v, &mut y);
        let m = y.iter().fold(0f32, |m, x| m.max(x.abs()));
        let s = if m > 0.0 { 127.0 / m } else { 0.0 };
        for (o, x) in out.iter_mut().zip(&y) {
            *o = (x * s).round().clamp(-127.0, 127.0) as i8;
        }
    }
}

/// The 4-bit code of a projected vector `y`: components scaled so the largest is +-7, rounded, stored as
/// `value + 8` (1..=15, never 0) two to a byte, so a valid code is never all zero. `out` is `y.len() / 2` bytes.
pub fn nibble_code(y: &[f32], out: &mut [u8]) {
    let m = y.iter().fold(0f32, |m, x| m.max(x.abs()));
    let s = if m > 0.0 { 7.0 / m } else { 0.0 };
    let q = |x: f32| ((x * s).round().clamp(-7.0, 7.0) as i32 + 8) as u8;
    for (o, p) in out.iter_mut().zip(y.as_chunks::<2>().0) {
        *o = q(p[0]) | (q(p[1]) << 4);
    }
}

/// Cosine between a projected (unit) float query and a 4-bit code from [`nibble_code`].
#[inline]
pub fn nibble_cosine(q: &[f32], code: &[u8]) -> f32 {
    let (mut dot, mut n2) = (0f32, 0i32);
    for (qs, &b) in q.as_chunks::<2>().0.iter().zip(code) {
        let (lo, hi) = ((b & 15) as i32 - 8, (b >> 4) as i32 - 8);
        dot += qs[0] * lo as f32 + qs[1] * hi as f32;
        n2 += lo * lo + hi * hi;
    }
    if n2 == 0 {
        0.0
    } else {
        dot / (n2 as f32).sqrt()
    }
}

/// Cosine between a projected (unit) float query and an int8 code.
#[inline]
pub fn int8_cosine(q: &[f32], code: &[u8]) -> f32 {
    let mut dot = [0f32; 4];
    let mut n2 = [0i32; 4];
    for (qs, cs) in q.as_chunks::<4>().0.iter().zip(code.as_chunks::<4>().0) {
        for k in 0..4 {
            let c = cs[k] as i8;
            dot[k] += qs[k] * c as f32;
            n2[k] += c as i32 * c as i32;
        }
    }
    let n2 = (n2[0] + n2[1] + n2[2] + n2[3]) as f32;
    if n2 == 0.0 {
        return 0.0;
    }
    ((dot[0] + dot[1]) + (dot[2] + dot[3])) / n2.sqrt()
}

/// Bounded top-k by score, higher first; among equal scores the lower slot
/// wins, so results are deterministic. A binary min-heap in a vector
/// allocated once per search; inserting is free when the score cannot enter.
pub struct TopK {
    k: usize,
    heap: Vec<(f32, u32)>,
}

#[inline(always)]
fn worse(a: (f32, u32), b: (f32, u32)) -> bool {
    // Is `a` a worse result than `b`?
    a.0 < b.0 || (a.0 == b.0 && a.1 > b.1)
}

impl TopK {
    pub fn new(k: usize) -> TopK {
        TopK { k, heap: Vec::with_capacity(k) }
    }

    /// Lowest score that can still enter (−∞ while not full).
    #[inline(always)]
    pub fn threshold(&self) -> f32 {
        if self.heap.len() < self.k {
            f32::NEG_INFINITY
        } else {
            self.heap[0].0
        }
    }

    #[inline]
    pub fn push(&mut self, score: f32, slot: u32) {
        if self.k == 0 {
            return;
        }
        let item = (score, slot);
        if self.heap.len() < self.k {
            self.heap.push(item);
            let mut i = self.heap.len() - 1;
            while i > 0 {
                let p = (i - 1) / 2;
                if worse(self.heap[i], self.heap[p]) {
                    self.heap.swap(i, p);
                    i = p;
                } else {
                    break;
                }
            }
        } else if worse(self.heap[0], item) {
            self.heap[0] = item;
            let n = self.heap.len();
            let mut i = 0;
            loop {
                let (l, r) = (2 * i + 1, 2 * i + 2);
                let mut m = i;
                if l < n && worse(self.heap[l], self.heap[m]) {
                    m = l;
                }
                if r < n && worse(self.heap[r], self.heap[m]) {
                    m = r;
                }
                if m == i {
                    break;
                }
                self.heap.swap(i, m);
                i = m;
            }
        }
    }

    /// The results, best first.
    pub fn into_sorted(mut self) -> Vec<(f32, u32)> {
        self.heap.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
        self.heap
    }
}

/// Level stored per slot: 0 = free (never matches), otherwise the slot's
/// lowest chunk level mapped monotonically into `1..=u32::MAX`. Levels
/// outside `i32` saturate; saturation can only let a slot through the mask
/// that the database then rejects, never hide one that is visible.
#[inline]
pub fn level_code(level: i64) -> u32 {
    (level.clamp(i32::MIN as i64 + 1, i32::MAX as i64) - i32::MIN as i64) as u32
}

/// Scans `codes` (one `bq.code_bytes()` record per slot) and `levels` (one
/// little-endian `u32` [`level_code`] per slot) and offers every slot whose
/// level is at or below `max_level_code` to `top`. Allocates nothing.
pub fn scan(bq: &BitQuery, codes: &[u8], levels: &[u8], max_level_code: u32, top: &mut TopK) {
    const BLOCK: usize = 256;
    let nb = bq.code_bytes();
    let n = (codes.len() / nb).min(levels.len() / 4);
    let mut thr = top.threshold();
    // Per block, first list the eligible slots without branching (a mask
    // that scatters levels would otherwise mispredict on every other slot),
    // then score only those.
    let mut eligible = [0u32; BLOCK];
    for (b, lvs) in levels[..n * 4].chunks(BLOCK * 4).enumerate() {
        let base = b * BLOCK;
        let mut m = 0;
        for (i, lv) in lvs.as_chunks::<4>().0.iter().enumerate() {
            let lv = u32::from_le_bytes([lv[0], lv[1], lv[2], lv[3]]);
            eligible[m] = (base + i) as u32;
            // 1 <= lv <= max: one comparison (a free slot wraps to u32::MAX).
            m += (lv.wrapping_sub(1) < max_level_code) as usize;
        }
        for &slot in &eligible[..m] {
            let s = slot as usize;
            let score = bq.score_raw(&codes[s * nb..(s + 1) * nb]);
            if score >= thr {
                top.push(score, slot);
                thr = top.threshold();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rnd(seed: u64, n: usize) -> Vec<f32> {
        let mut s = seed;
        (0..n).map(|_| (splitmix(&mut s) >> 11) as f32 / (1u64 << 53) as f32 - 0.5).collect()
    }

    #[test]
    fn asymmetric_score_matches_definition() {
        let q = rnd(1, 384);
        let v = rnd(2, 384);
        let mut code = [0u8; 48];
        sign_code(&v, &mut code);
        let bq = BitQuery::new(&q);
        let direct: f64 = q.iter().zip(&v).map(|(a, b)| *a as f64 * if *b > 0.0 { 1.0 } else { -1.0 }).sum();
        let qn = q.iter().map(|x| (*x as f64).powi(2)).sum::<f64>().sqrt();
        let cos = direct / (qn * (384f64).sqrt());
        assert!((bq.cosine(bq.score_raw(&code)) as f64 - cos).abs() < 1e-4);
    }

    #[test]
    fn hamming_counts_sign_agreement() {
        let a = rnd(3, 384);
        let b = rnd(4, 384);
        let (mut ca, mut cb) = ([0u8; 48], [0u8; 48]);
        sign_code(&a, &mut ca);
        sign_code(&b, &mut cb);
        let agree = a.iter().zip(&b).filter(|(x, y)| (**x > 0.0) == (**y > 0.0)).count() as i32;
        assert_eq!(hamming_similarity(&ca, &cb), agree - (384 - agree));
    }

    #[test]
    fn projection_is_orthonormal_and_deterministic() {
        let p = Projection::new(384, 128, 7);
        for i in 0..128 {
            for j in 0..128 {
                let d: f32 = p.rows[i * 384..(i + 1) * 384]
                    .iter()
                    .zip(&p.rows[j * 384..(j + 1) * 384])
                    .map(|(a, b)| a * b)
                    .sum();
                let want = if i == j { 1.0 } else { 0.0 };
                assert!((d - want).abs() < 1e-4, "{i},{j}: {d}");
            }
        }
        assert_eq!(p.rows, Projection::new(384, 128, 7).rows);
        assert_ne!(p.rows, Projection::new(384, 128, 8).rows);
    }

    #[test]
    fn int8_cosine_of_itself_is_near_one() {
        let p = Projection::new(384, 128, 1);
        let v = rnd(5, 384);
        let mut c = [0i8; 128];
        p.int8_code(&v, &mut c);
        let mut q = [0f32; 128];
        p.project(&v, &mut q);
        let bytes: Vec<u8> = c.iter().map(|x| *x as u8).collect();
        assert!(int8_cosine(&q, &bytes) > 0.999);
    }

    #[test]
    fn topk_keeps_best_with_deterministic_ties() {
        let mut t = TopK::new(3);
        for (s, i) in [(1.0, 5), (3.0, 1), (2.0, 9), (3.0, 0), (0.5, 2), (2.0, 4)] {
            t.push(s, i);
        }
        assert_eq!(t.into_sorted(), vec![(3.0, 0), (3.0, 1), (2.0, 4)]);
    }

    #[test]
    fn level_codes_are_monotone_and_never_free() {
        let ls = [i64::MIN, -5_000_000_000, i32::MIN as i64, -1, 0, 1, 7, i32::MAX as i64, i64::MAX];
        for w in ls.windows(2) {
            assert!(level_code(w[0]) <= level_code(w[1]));
        }
        assert!(ls.iter().all(|l| level_code(*l) >= 1));
    }

    #[test]
    fn scan_matches_brute_force() {
        let n = 2000;
        let q = rnd(11, 64);
        let bq = BitQuery::new(&q);
        let mut codes = vec![0u8; n * 8];
        let mut levels = vec![0u8; n * 4];
        let mut s = 99u64;
        for i in 0..n {
            let v = rnd(1000 + i as u64, 64);
            sign_code(&v, &mut codes[i * 8..(i + 1) * 8]);
            let l = (splitmix(&mut s) % 10) as i64 - 1; // -1 = free
            let c = if l < 0 { 0 } else { level_code(l) };
            levels[i * 4..i * 4 + 4].copy_from_slice(&c.to_le_bytes());
        }
        for max in [0i64, 3, 8, 100] {
            let mut top = TopK::new(25);
            scan(&bq, &codes, &levels, level_code(max), &mut top);
            let got = top.into_sorted();
            let mut want: Vec<(f32, u32)> = (0..n)
                .filter(|&i| {
                    let c = u32::from_le_bytes(levels[i * 4..i * 4 + 4].try_into().unwrap());
                    c != 0 && c <= level_code(max)
                })
                .map(|i| (bq.score_raw(&codes[i * 8..(i + 1) * 8]), i as u32))
                .collect();
            want.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
            want.truncate(25);
            assert_eq!(got, want, "max level {max}");
        }
    }
}
