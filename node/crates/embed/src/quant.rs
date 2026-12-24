//! Vector quantisation for the index (RFC 0002 §3.3).
//!
//! Two tiers:
//!
//! - **Sign-bit code**, always stored: one bit per dimension, `dim / 8`
//!   bytes (48 for a 384-dimension model). Searched asymmetrically: the
//!   question stays float32 and is scored against the bits.
//! - **Reduced int8 vector**, optional: the full vector is reduced to fewer
//!   dimensions by a [`Reducer`] and quantised to int8 (128 bytes at 128
//!   dimensions), used to rescore the best few hundred bit-code hits.
//!
//! ## Why a fixed seeded projection
//!
//! `bge-small-en-v1.5` is not Matryoshka-trained, so its first 128
//! dimensions are not a usable 128-dimension embedding. The reducer is
//! therefore a projection matrix. It must be the same matrix on every node
//! and in the cloud, or reduced vectors from different nodes would not be
//! comparable and routing would break (§3.3: "never a per-node fit"). So the
//! matrix is:
//!
//! - **generated once, at model build time**, from a recorded seed, by
//!   [`SeededProjection::generate`] (random ±1 entries from SplitMix64, rows
//!   orthonormalised by modified Gram-Schmidt in f64);
//! - **shipped as data** in the model directory, with its SHA-256 in the
//!   manifest, and loaded with [`SeededProjection::load`]. Nodes never
//!   regenerate it and never fit it to their own data.
//!
//! The generator uses only IEEE-exact operations (add, multiply, divide,
//! square root), so regenerating from the seed reproduces the file
//! bit-for-bit; the tests check that. Shipping the file anyway means a
//! change to the generator can never silently change the space.
//!
//! A random projection is data-independent. It preserves inner products
//! only approximately (Johnson-Lindenstrauss), so it loses more than a
//! learned reduction would (PCA fitted once on a public corpus and shipped
//! the same way is the obvious next candidate, behind the same trait). The
//! README records what it costs in retrieval quality.

use crate::error::{Error, Result};
use crate::model::hex;
use sha2::{Digest, Sha256};
use std::path::Path;

/// Bytes of a sign-bit code for `dims` dimensions.
pub const fn sign_code_len(dims: usize) -> usize {
    dims.div_ceil(8)
}

/// Sign-bit code of `v`: bit `i` (byte `i / 8`, bit `i % 8`, least
/// significant first) is 1 when `v[i] > 0`. Zero maps to 0.
pub fn sign_bits(v: &[f32]) -> Vec<u8> {
    let mut out = vec![0u8; sign_code_len(v.len())];
    sign_bits_into(v, &mut out);
    out
}

/// [`sign_bits`] into a caller buffer of exactly [`sign_code_len`] bytes.
///
/// # Panics
/// If `out` has the wrong length.
#[allow(clippy::panic)]
pub fn sign_bits_into(v: &[f32], out: &mut [u8]) {
    if out.len() != sign_code_len(v.len()) {
        panic!("sign_bits_into: buffer of {} bytes for {} dims", out.len(), v.len());
    }
    out.fill(0);
    for (i, &x) in v.iter().enumerate() {
        if x > 0.0 {
            out[i / 8] |= 1 << (i % 8);
        }
    }
}

/// Fixed-size sign code for a 384-dimension model.
pub fn sign_bits_384(v: &[f32; 384]) -> [u8; 48] {
    let mut out = [0u8; 48];
    sign_bits_into(v, &mut out);
    out
}

/// Asymmetric score of a float query against a sign code: `Σ q[i] · s[i]`
/// with `s[i] = +1` for a set bit and `-1` otherwise. For a fixed query this
/// orders codes the same way as the cosine with the ±1 vector.
pub fn asymmetric_score(query: &[f32], code: &[u8]) -> f32 {
    let mut s = 0.0f32;
    for (i, &q) in query.iter().enumerate() {
        let bit = (code[i / 8] >> (i % 8)) & 1;
        s += if bit == 1 { q } else { -q };
    }
    s
}

/// Hamming distance between two sign codes.
pub fn hamming(a: &[u8], b: &[u8]) -> u32 {
    a.iter().zip(b).map(|(x, y)| (x ^ y).count_ones()).sum()
}

/// Symmetric int8 quantisation with a per-vector scale: the largest
/// magnitude maps to 127. The scale is not returned: the int8 tier is only
/// compared by cosine ([`cosine_f32_i8`]), which does not depend on it.
pub fn quantize_i8(v: &[f32]) -> Vec<i8> {
    let max = v.iter().fold(0.0f32, |m, x| m.max(x.abs()));
    if max == 0.0 {
        return vec![0; v.len()];
    }
    let k = 127.0 / max;
    v.iter().map(|x| (x * k).round().clamp(-127.0, 127.0) as i8).collect()
}

/// Cosine between a float vector and an int8 code. Zero if either is zero.
pub fn cosine_f32_i8(q: &[f32], code: &[i8]) -> f32 {
    let (mut dot, mut qq, mut cc) = (0.0f32, 0.0f32, 0.0f32);
    for (&a, &b) in q.iter().zip(code) {
        let b = b as f32;
        dot += a * b;
        qq += a * a;
        cc += b * b;
    }
    if qq == 0.0 || cc == 0.0 {
        0.0
    } else {
        dot / (qq.sqrt() * cc.sqrt())
    }
}

/// Reduces a model vector to fewer dimensions for the int8 tier. One
/// implementation per model, shipped with it; the identity goes into the
/// index's `quantisation` meta value.
pub trait Reducer: Send + Sync {
    /// Input dimension (the model's).
    fn input_dims(&self) -> usize;
    /// Output dimension.
    fn output_dims(&self) -> usize;
    /// Stable identity of the reduction, including a hash of its data.
    fn id(&self) -> String;
    /// Writes the reduced vector of `v` into `out` (`output_dims` long).
    fn reduce_into(&self, v: &[f32], out: &mut [f32]);

    /// The reduced vector, L2-normalised.
    fn reduce(&self, v: &[f32]) -> Vec<f32> {
        let mut out = vec![0.0; self.output_dims()];
        self.reduce_into(v, &mut out);
        let n = out.iter().map(|x| x * x).sum::<f32>().sqrt();
        if n > 0.0 {
            out.iter_mut().for_each(|x| *x /= n);
        }
        out
    }

    /// The int8 code stored in the index: [`quantize_i8`] of
    /// [`Reducer::reduce`].
    fn code(&self, v: &[f32]) -> Vec<i8> {
        quantize_i8(&self.reduce(v))
    }
}

const PROJ_MAGIC: &[u8; 8] = b"SWPROJ1\0";
const PROJ_HEADER: usize = 8 + 4 + 4 + 8;

/// A fixed `out × in` matrix with orthonormal rows, generated from a seed at
/// model build time and shipped as a file (see the module docs).
///
/// File format, little-endian: magic `SWPROJ1\0`, `u32` in, `u32` out,
/// `u64` seed, then `out × in` `f32` row-major.
#[derive(Debug, Clone, PartialEq)]
pub struct SeededProjection {
    input: usize,
    output: usize,
    seed: u64,
    rows: Vec<f32>,
    sha256: String,
}

impl SeededProjection {
    /// Generates the matrix. Only the model build calls this; nodes
    /// [`load`](Self::load) the shipped file.
    pub fn generate(seed: u64, input: usize, output: usize) -> Result<Self> {
        if output == 0 || output > input {
            return Err(Error::Invalid(format!("projection {input} -> {output}: output must be 1..=input")));
        }
        let mut state = seed;
        let mut rows64 = vec![0.0f64; output * input];
        for x in rows64.iter_mut() {
            *x = if splitmix64(&mut state) >> 63 == 1 { 1.0 } else { -1.0 };
        }
        // Modified Gram-Schmidt. ±1 rows in 384 dimensions are linearly
        // independent with overwhelming probability; a degenerate draw is
        // rejected rather than silently producing a rank-deficient matrix.
        for r in 0..output {
            for p in 0..r {
                let (done, cur) = rows64.split_at_mut(r * input);
                let prev = &done[p * input..(p + 1) * input];
                let row = &mut cur[..input];
                let d: f64 = row.iter().zip(prev).map(|(a, b)| a * b).sum();
                row.iter_mut().zip(prev).for_each(|(a, b)| *a -= d * b);
            }
            let row = &mut rows64[r * input..(r + 1) * input];
            let n = row.iter().map(|a| a * a).sum::<f64>().sqrt();
            if n < 1e-6 {
                return Err(Error::Invalid(format!("seed {seed} gives a degenerate row {r}; pick another seed")));
            }
            row.iter_mut().for_each(|a| *a /= n);
        }
        let rows: Vec<f32> = rows64.iter().map(|&x| x as f32).collect();
        let mut p = SeededProjection { input, output, seed, rows, sha256: String::new() };
        p.sha256 = hex(&Sha256::digest(p.to_bytes()));
        Ok(p)
    }

    /// Serialised file contents.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut b = Vec::with_capacity(PROJ_HEADER + self.rows.len() * 4);
        b.extend_from_slice(PROJ_MAGIC);
        b.extend_from_slice(&(self.input as u32).to_le_bytes());
        b.extend_from_slice(&(self.output as u32).to_le_bytes());
        b.extend_from_slice(&self.seed.to_le_bytes());
        for x in &self.rows {
            b.extend_from_slice(&x.to_le_bytes());
        }
        b
    }

    /// Parses file contents.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        let bad = |m: &str| Error::Invalid(format!("projection file: {m}"));
        if bytes.len() < PROJ_HEADER || &bytes[..8] != PROJ_MAGIC {
            return Err(bad("bad magic"));
        }
        let u32_at = |o: usize| u32::from_le_bytes([bytes[o], bytes[o + 1], bytes[o + 2], bytes[o + 3]]);
        let input = u32_at(8) as usize;
        let output = u32_at(12) as usize;
        let mut seed = [0u8; 8];
        seed.copy_from_slice(&bytes[16..24]);
        let seed = u64::from_le_bytes(seed);
        if output == 0 || output > input || bytes.len() != PROJ_HEADER + input * output * 4 {
            return Err(bad("size does not match header"));
        }
        let rows = bytes[PROJ_HEADER..].as_chunks::<4>().0.iter().map(|c| f32::from_le_bytes(*c)).collect();
        Ok(SeededProjection { input, output, seed, rows, sha256: hex(&Sha256::digest(bytes)) })
    }

    /// Writes the file.
    pub fn save(&self, path: &Path) -> Result<()> {
        std::fs::write(path, self.to_bytes()).map_err(|e| Error::io(path, e))
    }

    /// Reads the file. Callers that got the path from a manifest have
    /// already checked its hash.
    pub fn load(path: &Path) -> Result<Self> {
        let bytes = std::fs::read(path).map_err(|e| Error::io(path, e))?;
        Self::from_bytes(&bytes)
    }

    /// The seed recorded in the file.
    pub fn seed(&self) -> u64 {
        self.seed
    }

    /// SHA-256 of the file contents.
    pub fn sha256(&self) -> &str {
        &self.sha256
    }
}

impl Reducer for SeededProjection {
    fn input_dims(&self) -> usize {
        self.input
    }
    fn output_dims(&self) -> usize {
        self.output
    }
    fn id(&self) -> String {
        format!("proj-pm1-gs/{}x{}/seed:{}/sha256:{}", self.output, self.input, self.seed, &self.sha256[..16])
    }
    #[allow(clippy::panic)]
    fn reduce_into(&self, v: &[f32], out: &mut [f32]) {
        if v.len() != self.input || out.len() != self.output {
            panic!("projection {}x{} applied to {} -> {}", self.output, self.input, v.len(), out.len());
        }
        for (o, row) in out.iter_mut().zip(self.rows.chunks_exact(self.input)) {
            *o = row.iter().zip(v).map(|(a, b)| a * b).sum();
        }
    }
}

fn splitmix64(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sign_bits_layout() {
        let v = [1.0, -1.0, 0.0, 2.0, -0.5, 0.1, 0.0, -3.0, 4.0];
        let b = sign_bits(&v);
        assert_eq!(b, vec![0b0010_1001, 0b0000_0001]);
        assert_eq!(sign_code_len(384), 48);
        let mut v384 = [0.0f32; 384];
        v384[383] = 1.0;
        assert_eq!(sign_bits_384(&v384)[47], 0x80);
    }

    #[test]
    fn asymmetric_score_matches_definition() {
        let q = [0.5, -0.25, 1.0];
        let code = sign_bits(&[1.0, 1.0, -1.0]);
        assert!((asymmetric_score(&q, &code) - (0.5 - 0.25 - 1.0)).abs() < 1e-6);
        assert_eq!(hamming(&[0b1010], &[0b0110]), 2);
    }

    #[test]
    fn int8_roundtrip_keeps_cosine() {
        let v: Vec<f32> = (0..128).map(|i| ((i * 37 % 11) as f32 - 5.0) / 7.0).collect();
        let c = quantize_i8(&v);
        assert_eq!(c.iter().map(|x| x.unsigned_abs()).max(), Some(127));
        assert!(cosine_f32_i8(&v, &c) > 0.9999);
        assert_eq!(quantize_i8(&[0.0; 4]), vec![0; 4]);
        assert_eq!(cosine_f32_i8(&[0.0; 4], &[1; 4]), 0.0);
    }

    #[test]
    fn projection_is_orthonormal_and_reproducible() -> Result<()> {
        let p = SeededProjection::generate(42, 384, 128)?;
        for i in [0usize, 7, 127] {
            for j in [0usize, 7, 127] {
                let d: f32 = p.rows[i * 384..(i + 1) * 384]
                    .iter()
                    .zip(&p.rows[j * 384..(j + 1) * 384])
                    .map(|(a, b)| a * b)
                    .sum();
                let want = if i == j { 1.0 } else { 0.0 };
                assert!((d - want).abs() < 1e-5, "row {i}·{j} = {d}");
            }
        }
        let again = SeededProjection::generate(42, 384, 128)?;
        assert_eq!(p.to_bytes(), again.to_bytes());
        assert_ne!(p.to_bytes(), SeededProjection::generate(43, 384, 128)?.to_bytes());
        let parsed = SeededProjection::from_bytes(&p.to_bytes())?;
        assert_eq!(parsed, p);
        assert!(p.id().starts_with("proj-pm1-gs/128x384/seed:42/sha256:"));
        Ok(())
    }

    #[test]
    fn projection_rejects_bad_files() {
        assert!(SeededProjection::from_bytes(b"nope").is_err());
        let Ok(p) = SeededProjection::generate(1, 16, 8) else { unreachable!() };
        let mut b = p.to_bytes();
        b.pop();
        assert!(SeededProjection::from_bytes(&b).is_err());
        assert!(SeededProjection::generate(1, 8, 16).is_err());
    }

    #[test]
    fn reduce_preserves_inner_products_roughly() -> Result<()> {
        // A JL sanity check, not a quality claim: for random unit vectors the
        // reduced cosine tracks the original one.
        let p = SeededProjection::generate(9, 384, 128)?;
        let mut s = 5u64;
        let mut unit = || {
            let mut v: Vec<f32> =
                (0..384).map(|_| (splitmix64(&mut s) >> 40) as f32 / (1u64 << 24) as f32 - 0.5).collect();
            let n = v.iter().map(|x| x * x).sum::<f32>().sqrt();
            v.iter_mut().for_each(|x| *x /= n);
            v
        };
        let a = unit();
        let mut b = unit();
        // Make b correlated with a (cosine about 0.8).
        b.iter_mut().zip(&a).for_each(|(y, x)| *y = 0.6 * *y + 0.8 * x);
        let cos = |x: &[f32], y: &[f32]| {
            let d: f32 = x.iter().zip(y).map(|(p, q)| p * q).sum();
            d / (x.iter().map(|p| p * p).sum::<f32>().sqrt() * y.iter().map(|p| p * p).sum::<f32>().sqrt())
        };
        let full = cos(&a, &b);
        let red = cos(&p.reduce(&a), &p.reduce(&b));
        assert!((full - red).abs() < 0.15, "full {full} reduced {red}");
        Ok(())
    }
}
