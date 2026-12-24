//! The vector index (RFC 0002 §3.3): fixed-width records per slot in
//! memory-mapped files beside `index.db`, an exact scan with the level mask,
//! and optional int8 rescoring.
//!
//! A slot belongs to a distinct text (`texts.slot`), not to a chunk: with
//! deduplication several chunks, possibly at different levels, share it, so
//! the level stored for a slot is the lowest level of the chunks that use
//! the text.
//!
//! # Consistency with the SQLite transaction
//!
//! SQLite is the truth; the files are written in an order that makes every
//! crash point safe, and anything that cannot be ordered is checked or
//! rebuilt.
//!
//! 1. **Records are written before the commit, into slots that are free in
//!    the committed state.** A new text's sign code, int8 code and owner
//!    (its `text_id`) go into its slot inside the file's transaction, and the
//!    files are `fdatasync`ed before `COMMIT`. A crash before the commit
//!    leaves bytes in a slot SQLite still lists as free; a commit that
//!    reaches the disk implies the records reached it first.
//! 2. **Slots freed in a transaction are not reused in that transaction.**
//!    They go into `free_slots` only at its end. Otherwise a batch could
//!    overwrite the record of a text that is still live in the committed
//!    state, and a crash before the commit would leave that text with
//!    another text's vector.
//! 3. **Levels are applied after the commit.** The level array is a cache of
//!    `min(chunks.level)` per text, computed inside the transaction and
//!    written to the mapped file once the commit succeeds; free slots read
//!    as 0 and never match. A crash between the commit and that write is
//!    caught at the next open: the `.lvl` header carries a clean flag that is
//!    set only by an orderly close (after syncing everything), so any other
//!    exit rebuilds the level array from SQLite and checks every live text's
//!    owner record. A mismatch there is reported as
//!    [`Error::VectorStore`], never served.
//! 4. **Every hit is verified against the reader's snapshot.** The scan
//!    reads score and owner together under the files' read lock; the reader
//!    then requires that the owner text exists in its snapshot *with that
//!    slot*, and finds a chunk of it at or below the caller's level. Text ids
//!    are never reused, so a score can only be reported for the text whose
//!    vector produced it, and the level filter is exact whatever the mask
//!    held at scan time (the mask only makes the scan cheap).
//!
//! The files are guarded by an `RwLock` (searches share it; the writer takes
//! it briefly to write records and apply levels) and locked with `flock`
//! against a second `Index` on the same database.

mod cluster;
mod files;
#[doc(hidden)]
pub use files::counter_log;
pub mod quant;

pub use cluster::{assign, Recluster};

pub use quant::{
    hamming_similarity, int8_cosine, level_code, nibble_code, nibble_cosine, scan, sign_code, BitQuery, Projection,
    TopK,
};

use crate::error::{Error, Result};
use crate::schema::{self, key};
use crate::store::Reader;
use files::VectorFiles;
use rusqlite::{params, Connection, OptionalExtension};
use secrets::StoreKey;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::RwLock;

/// The embedding model and the vector layout an index is built for (§6.3).
/// Stored in `meta` when the index is created and checked at every open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VectorConfig {
    pub model_id: String,
    pub model_rev: String,
    /// Dimension of the model's vectors; a multiple of 32.
    pub dim: usize,
    /// The optional int8 rescoring tier.
    pub int8: Option<Int8Tier>,
    /// The 4-bit hot tier (RFC 0002 §3.9): full-dimension 4-bit codes, kept only for files that queries hit.
    pub hot: Option<HotTier>,
}

/// The 4-bit hot tier. `seed` fixes the rotation (part of the file format); the two limits are policy and
/// may change between opens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HotTier {
    /// Seed of the full-dimension rotation the 4-bit codes are taken in.
    pub seed: u64,
    /// Most texts holding a 4-bit code at once; promoting past it demotes the least recently queried files.
    pub max_slots: usize,
    /// Files with more texts than this are never promoted.
    pub max_file_slots: usize,
}

/// int8 tier: a fixed orthonormal projection to `dims` dimensions derived
/// from `seed` (the same everywhere; never fitted per node).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Int8Tier {
    /// Projected dimensions, a multiple of 4 and at most the model's.
    pub dims: usize,
    pub seed: u64,
}

impl VectorConfig {
    /// The `meta.quantisation` value: `b1`, or `b1+i8p{dims}s{seed}`.
    pub fn quantisation(&self) -> String {
        let base = match self.int8 {
            None => "b1".into(),
            Some(t) => format!("b1+i8p{}s{}", t.dims, t.seed),
        };
        match self.hot {
            None => base,
            Some(c) => format!("{base}+i4s{}", c.seed),
        }
    }

    fn fingerprint(&self) -> u64 {
        crate::hash64(
            format!("{}\0{}\0{}\0{}", self.model_id, self.model_rev, self.dim, self.quantisation()).as_bytes(),
        )
    }

    fn validate(&self) -> Result<()> {
        if self.dim == 0 || !self.dim.is_multiple_of(32) {
            return Err(Error::Invalid(format!("vector dimension {} is not a positive multiple of 32", self.dim)));
        }
        if self.hot.is_some() && !self.dim.is_multiple_of(2) {
            return Err(Error::Invalid("the 4-bit tier needs an even dimension".into()));
        }
        if let Some(t) = self.int8 {
            if t.dims == 0 || !t.dims.is_multiple_of(4) || t.dims > self.dim {
                return Err(Error::Invalid(format!(
                    "int8 tier of {} dimensions for a {}-dimension model",
                    t.dims, self.dim
                )));
            }
        }
        Ok(())
    }

    /// Bytes of a sign-bit code.
    pub fn code_bytes(&self) -> usize {
        self.dim / 8
    }
}

/// One vector's stored form: its sign-bit code and, with the tier, its int8
/// code. Made by [`crate::Index::encode_vector`] from a float vector, or
/// supplied pre-quantised with [`VectorCodes::new`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VectorCodes {
    pub(crate) bits: Vec<u8>,
    pub(crate) int8: Option<Vec<u8>>,
}

impl VectorCodes {
    /// Pre-quantised codes: `bits` as [`sign_code`] writes them, `int8` as
    /// [`Projection::int8_code`] does (two's complement bytes). Lengths are
    /// checked when the file is indexed.
    pub fn new(bits: Vec<u8>, int8: Option<Vec<u8>>) -> VectorCodes {
        VectorCodes { bits, int8 }
    }
    pub fn bits(&self) -> &[u8] {
        &self.bits
    }
    pub fn int8(&self) -> Option<&[u8]> {
        self.int8.as_deref()
    }
}

/// A vector hit: a distinct text, the chunk the caller may see it through
/// (the oldest visible one), and its score: the cosine between the query and
/// the sign vector, or, when rescored, the cosine in the int8 tier.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VectorHit {
    pub chunk_id: i64,
    pub text_id: i64,
    pub score: f32,
}

/// Running per-band sums for routing centroids (§9.2): over every chunk of
/// a cluster of the band, how many have each sign bit set. Exact under
/// insert and delete (integer counts of stored codes); see `cluster`.
#[derive(Debug, Clone, PartialEq)]
pub struct BandSums {
    pub band: u8,
    pub cluster_id: i64,
    /// Chunks counted.
    pub n: i64,
    /// Per dimension, chunks whose sign bit is set.
    pub ones: Vec<u32>,
}

impl BandSums {
    /// Mean of the chunks' ±1 sign vectors (not normalised).
    pub fn centroid(&self) -> Vec<f32> {
        let n = self.n.max(1) as f32;
        self.ones.iter().map(|&c| 2.0 * c as f32 / n - 1.0).collect()
    }

    /// The band-level total of several clusters of one band: `n` and `ones`
    /// summed, `cluster_id` -1. `None` if the list is empty or mixes bands
    /// or dimensions.
    pub fn merge(parts: &[BandSums]) -> Option<BandSums> {
        let first = parts.first()?;
        let mut out = BandSums { band: first.band, cluster_id: -1, n: 0, ones: vec![0; first.ones.len()] };
        for p in parts {
            if p.band != out.band || p.ones.len() != out.ones.len() {
                return None;
            }
            out.n += p.n;
            for (o, x) in out.ones.iter_mut().zip(&p.ones) {
                *o += x;
            }
        }
        Some(out)
    }
}

/// Extra candidates taken beyond `k`, so a hit dropped by the snapshot check
/// (a write racing the search) rarely shortens the list.
const MARGIN: usize = 8;

pub(crate) struct VectorStore {
    pub(crate) cfg: VectorConfig,
    pub(crate) proj: Option<Projection>,
    /// The rotation of the 4-bit tier.
    pub(crate) nib_proj: Option<Projection>,
    pub(crate) files: RwLock<VectorFiles>,
    /// Set before a commit whose levels are not yet in the level array and
    /// cleared once they are; an orderly close marks the files clean only if
    /// it is clear.
    pub(crate) unapplied: AtomicBool,
    /// The next text id this store hands out (encrypted indexes only; see
    /// [`VectorStore::alloc_text_id`]).
    next_id: std::sync::Mutex<i64>,
}

/// Text ids reserved at a time (one header sync per block).
const ID_BLOCK: i64 = 4096;

/// What a transaction did to the vector side, finished just before its
/// commit and applied just after.
#[derive(Default)]
pub(crate) struct Pending {
    /// Records written (slot, text_id), to sync before the commit and to
    /// blank after a rollback.
    pub(crate) written: Vec<(i64, i64)>,
    /// Texts whose lowest level may have changed.
    pub(crate) touched: BTreeSet<i64>,
    /// Slots released; they join `free_slots` at the end of the transaction.
    pub(crate) freed: Vec<i64>,
    /// (band, cluster) → (chunk count delta, per-dimension set-bit count delta).
    pub(crate) clusters: BTreeMap<(u8, i64), (i64, Vec<i64>)>,
    /// Codebooks of the bands touched, loaded on first use in the transaction.
    pub(crate) books: BTreeMap<u8, Vec<(i64, Vec<i8>)>>,
    /// (slot, level code) computed inside the transaction, applied after it.
    pub(crate) levels: Vec<(usize, u32)>,
}

fn lock_err<T>(_: T) -> Error {
    Error::VectorStore("vector lock poisoned".into())
}

impl VectorStore {
    /// Opens the files beside `db`, recovering the level array from SQLite
    /// after anything but an orderly close.
    pub(crate) fn open(db: &Path, cfg: VectorConfig, conn: &Connection, key: Option<&StoreKey>) -> Result<VectorStore> {
        cfg.validate()?;
        let texts: i64 = conn.query_row("SELECT count(*) FROM texts", [], |r| r.get(0))?;
        let (mut files, fresh) = VectorFiles::open(
            db,
            cfg.code_bytes(),
            cfg.int8.map(|t| t.dims),
            cfg.hot.map(|_| cfg.dim / 2),
            cfg.fingerprint(),
            texts == 0,
            key,
        )?;
        if fresh && texts > 0 {
            return Err(Error::VectorStore(format!("the index has {texts} texts but its vector files were missing")));
        }
        let next: i64 = schema::get_meta(conn, key::NEXT_SLOT)?.unwrap_or(0);
        files.ensure(next as usize)?;
        files.high = next as usize;
        if fresh || !files.clean() {
            rebuild_levels(&mut files, conn)?;
        }
        files.set_clean(false)?;
        let proj = cfg.int8.map(|t| Projection::new(cfg.dim, t.dims, t.seed));
        let nib_proj = cfg.hot.map(|c| Projection::new(cfg.dim, cfg.dim, c.seed));
        // Ids after a crash start past anything that may have been written.
        let seq: i64 = conn
            .query_row("SELECT seq FROM sqlite_sequence WHERE name = 'texts'", [], |r| r.get(0))
            .optional()?
            .unwrap_or(0);
        let next_id = files.reserved_upto().unwrap_or(0).max(seq + 1);
        Ok(VectorStore {
            next_id: std::sync::Mutex::new(next_id),
            cfg,
            proj,
            nib_proj,
            files: RwLock::new(files),
            unapplied: AtomicBool::new(false),
        })
    }

    pub(crate) fn encode(&self, v: &[f32]) -> Result<VectorCodes> {
        if v.len() != self.cfg.dim {
            return Err(Error::Invalid(format!(
                "vector of {} dimensions, the index expects {}",
                v.len(),
                self.cfg.dim
            )));
        }
        if v.iter().any(|x| !x.is_finite()) {
            return Err(Error::Invalid("vector has a non-finite component".into()));
        }
        let mut bits = vec![0u8; self.cfg.code_bytes()];
        sign_code(v, &mut bits);
        let int8 = self.proj.as_ref().map(|p| {
            let mut c = vec![0i8; p.dims()];
            p.int8_code(v, &mut c);
            c.into_iter().map(|x| x as u8).collect()
        });
        Ok(VectorCodes { bits, int8 })
    }

    pub(crate) fn check_codes(&self, c: &VectorCodes) -> Result<()> {
        let want_i8 = self.cfg.int8.map(|t| t.dims);
        if c.bits.len() != self.cfg.code_bytes() || c.int8.as_ref().map(Vec::len) != want_i8 {
            return Err(Error::Invalid(format!(
                "codes of {} + {:?} bytes, the index expects {} + {:?}",
                c.bits.len(),
                c.int8.as_ref().map(Vec::len),
                self.cfg.code_bytes(),
                want_i8
            )));
        }
        Ok(())
    }

    /// For an encrypted index, the id the next new text must get: ids come
    /// from a counter outside SQLite's transaction, so a rolled-back or
    /// crashed transaction burns its ids and no id ever encrypts two records
    /// (the keystream depends on it). `sqlite_next` is the id SQLite would
    /// pick. `None` for a plaintext index (its ids are SQLite's own).
    pub(crate) fn alloc_text_id(&self, sqlite_next: i64) -> Result<Option<i64>> {
        let mut f = self.files.write().map_err(lock_err)?;
        let Some(reserved) = f.reserved_upto() else {
            return Ok(None);
        };
        let mut next = self.next_id.lock().map_err(lock_err)?;
        let id = (*next).max(sqlite_next);
        if id >= reserved {
            f.reserve(id + ID_BLOCK)?;
        }
        *next = id + 1;
        Ok(Some(id))
    }

    /// Writes a new text's record into its (free) slot.
    pub(crate) fn write_record(&self, slot: usize, text_id: i64, c: &VectorCodes) -> Result<()> {
        let mut f = self.files.write().map_err(lock_err)?;
        f.ensure(slot + 1)?;
        f.write_record(slot, text_id, &c.bits, c.int8.as_deref());
        Ok(())
    }

    /// The sign code stored in a live slot.
    pub(crate) fn bits_of(&self, slot: usize) -> Result<Vec<u8>> {
        let f = self.files.read().map_err(lock_err)?;
        if slot >= f.capacity() {
            return Err(Error::VectorStore(format!("slot {slot} beyond the files")));
        }
        Ok(f.bits_of(slot))
    }

    pub(crate) fn sync_records(&self) -> Result<()> {
        self.files.write().map_err(lock_err)?.sync_records()
    }

    pub(crate) fn apply(&self, p: &Pending, high: usize) -> Result<()> {
        let mut f = self.files.write().map_err(lock_err)?;
        f.ensure(high)?;
        for &(slot, code) in &p.levels {
            f.set_level_code(slot, code);
        }
        f.high = f.high.max(high);
        Ok(())
    }

    /// After a rollback: blank the owner of records written for texts that
    /// never committed (not needed for correctness, since those slots are
    /// free and fail the owner check, but it keeps the files tidy).
    pub(crate) fn discard(&self, p: &Pending) {
        if let Ok(mut f) = self.files.write() {
            for &(slot, text_id) in &p.written {
                if (slot as usize) < f.capacity() && f.owner_of(slot as usize) == text_id {
                    f.set_owner(slot as usize, 0);
                }
            }
        }
    }

    pub(crate) fn sizes(&self) -> Vec<(&'static str, u64)> {
        self.files.read().map(|f| f.sizes()).unwrap_or_default()
    }
}

impl Drop for VectorStore {
    fn drop(&mut self) {
        if self.unapplied.load(Ordering::SeqCst) {
            return; // leave the files dirty: the next open rebuilds
        }
        if let Ok(f) = self.files.get_mut() {
            let _ = f.set_clean(true);
        }
    }
}

/// Rewrites the level array from SQLite and checks that every live text's
/// slot holds a record written for it.
fn rebuild_levels(f: &mut VectorFiles, conn: &Connection) -> Result<()> {
    let cap = f.capacity();
    for s in 0..cap {
        f.set_level_code(s, 0);
    }
    let mut stmt = conn.prepare(
        "SELECT t.text_id, t.slot, (SELECT min(c.level) FROM chunks c WHERE c.text_id = t.text_id)
         FROM texts t",
    )?;
    let mut rows = stmt.query([])?;
    let mut bad = 0u64;
    let mut first_bad = None;
    while let Some(r) = rows.next()? {
        let (text_id, slot, level): (i64, i64, Option<i64>) = (r.get(0)?, r.get(1)?, r.get(2)?);
        let s = slot as usize;
        if slot < 0 || s >= cap || f.owner_of(s) != text_id {
            bad += 1;
            first_bad.get_or_insert(text_id);
            continue;
        }
        if let Some(l) = level {
            f.set_level_code(s, level_code(l));
        }
    }
    if bad > 0 {
        return Err(Error::VectorStore(format!(
            "{bad} texts have no vector record in their slot (first text_id {first_bad:?}); rebuild the index"
        )));
    }
    f.sync_all()?;
    Ok(())
}

/// Lowest chunk level of each touched text that still exists, as
/// (slot, level code); freed slots as (slot, 0). Runs inside the transaction.
pub(crate) fn compute_levels(conn: &Connection, p: &mut Pending) -> Result<()> {
    let mut stmt = conn.prepare_cached(
        "SELECT t.slot, (SELECT min(c.level) FROM chunks c WHERE c.text_id = t.text_id)
         FROM texts t WHERE t.text_id = ?1",
    )?;
    let mut levels = Vec::with_capacity(p.touched.len() + p.freed.len());
    for &slot in &p.freed {
        levels.push((slot as usize, 0u32));
    }
    for &t in &p.touched {
        if let Some((slot, lvl)) =
            stmt.query_row([t], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, Option<i64>>(1)?))).optional()?
        {
            levels.push((slot as usize, lvl.map(level_code).unwrap_or(0)));
        }
    }
    p.levels = levels;
    Ok(())
}

/// Adds (or subtracts) one chunk's sign code to the sums of its cluster in
/// its band, the cluster being [`assign`]ed from the band's codebook.
pub(crate) fn count_chunk(conn: &Connection, p: &mut Pending, band: u8, bits: &[u8], sign: i64) -> Result<()> {
    if let std::collections::btree_map::Entry::Vacant(e) = p.books.entry(band) {
        e.insert(cluster::load_codebook(conn, band)?);
    }
    let cl = assign(bits, &p.books[&band]);
    let e = p.clusters.entry((band, cl)).or_insert_with(|| (0, vec![0; bits.len() * 8]));
    e.0 += sign;
    for (j, &b) in bits.iter().enumerate() {
        let mut b = b;
        while b != 0 {
            let k = b.trailing_zeros() as usize;
            e.1[j * 8 + k] += sign;
            b &= b - 1;
        }
    }
    Ok(())
}

/// Folds the transaction's cluster deltas into `clusters`.
pub(crate) fn flush_clusters(conn: &Connection, p: &Pending, dim: usize) -> Result<()> {
    for (&(band, cl), (dn, dones)) in &p.clusters {
        if *dn == 0 && dones.iter().all(|&x| x == 0) {
            continue;
        }
        let row: Option<(i64, Vec<u8>)> = conn
            .prepare_cached("SELECT n, sum FROM clusters WHERE band = ?1 AND cluster_id = ?2")?
            .query_row(params![band, cl], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        let (mut n, mut ones) = match row {
            Some((n, blob)) => (n, decode_ones(&blob)),
            None => (0, vec![0u32; dim]),
        };
        n += dn;
        if n < 0 || ones.len() != dim {
            return Err(Error::VectorStore(format!("cluster sums of band {band} cluster {cl} went negative")));
        }
        for (o, d) in ones.iter_mut().zip(dones) {
            let v = *o as i64 + d;
            if v < 0 || v > n {
                return Err(Error::VectorStore(format!("cluster sums of band {band} cluster {cl} are inconsistent")));
            }
            *o = v as u32;
        }
        if n == 0 {
            conn.prepare_cached("DELETE FROM clusters WHERE band = ?1 AND cluster_id = ?2")?
                .execute(params![band, cl])?;
        } else {
            let blob: Vec<u8> = ones.iter().flat_map(|x| x.to_le_bytes()).collect();
            conn.prepare_cached(
                "INSERT INTO clusters (band, cluster_id, n, sum) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT (band, cluster_id) DO UPDATE SET n = excluded.n, sum = excluded.sum",
            )?
            .execute(params![band, cl, n, blob])?;
        }
    }
    Ok(())
}

pub(crate) fn decode_ones(blob: &[u8]) -> Vec<u32> {
    blob.as_chunks::<4>().0.iter().map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect()
}

/// Least-squares line `y = a x + b` through at least `MIN_FIT` points whose `x` values differ; `None` otherwise.
fn calibrate(pts: &[(f64, f64)]) -> Option<(f64, f64)> {
    const MIN_FIT: usize = 8;
    if pts.len() < MIN_FIT {
        return None;
    }
    let n = pts.len() as f64;
    let (sx, sy) = pts.iter().fold((0.0, 0.0), |(a, b), p| (a + p.0, b + p.1));
    let (mx, my) = (sx / n, sy / n);
    let sxx: f64 = pts.iter().map(|p| (p.0 - mx).powi(2)).sum();
    if sxx < 1e-12 {
        return None;
    }
    let sxy: f64 = pts.iter().map(|p| (p.0 - mx) * (p.1 - my)).sum();
    let a = sxy / sxx;
    Some((a, my - a * mx))
}

impl Reader<'_> {
    fn vstore(&self) -> Result<&VectorStore> {
        self.inner.vectors.as_ref().ok_or_else(|| Error::Invalid("this index has no vectors".into()))
    }

    /// The `k` texts whose vectors score best against `query`, among those
    /// with a chunk at or below `max_level`: an exact scan of the sign-bit
    /// codes with the float query (asymmetric scoring). With `rescore > 0`
    /// the best `rescore` are re-ranked with the int8 tier, which must exist.
    pub fn vector_search(&self, query: &[f32], max_level: i64, k: usize, rescore: usize) -> Result<Vec<VectorHit>> {
        let vs = self.vstore()?;
        if query.len() != vs.cfg.dim {
            return Err(Error::Invalid(format!("query of {} dimensions, the index has {}", query.len(), vs.cfg.dim)));
        }
        if k == 0 {
            return Ok(Vec::new());
        }
        let bq = BitQuery::new(query);
        // Rescoring uses what each candidate has: its 4-bit code (a queried file), else the int8 tier, else the
        // sign-bit estimate. All three estimate the cosine, so the mixed list sorts on one scale.
        let (pq, pn) = if rescore > 0 {
            if vs.proj.is_none() && vs.nib_proj.is_none() {
                return Err(Error::Invalid("rescoring asked of an index without the int8 or 4-bit tier".into()));
            }
            let project = |p: &Option<Projection>| {
                p.as_ref().map(|p| {
                    let mut y = vec![0f32; p.dims()];
                    p.project(query, &mut y);
                    y
                })
            };
            (project(&vs.proj), project(&vs.nib_proj))
        } else {
            (None, None)
        };
        let rescoring = pq.is_some() || pn.is_some();
        let want = k + MARGIN;
        // (score, slot, owner), best first, read under one lock.
        let cands: Vec<(f32, usize, i64)> = {
            let f = vs.files.read().map_err(lock_err)?;
            let n = f.high.min(f.capacity());
            let mut top = TopK::new(if rescoring { rescore.max(want) } else { want });
            f.scan(&bq, n, level_code(max_level), &mut top);
            // (score, slot, bit estimate, 4-bit cosine when the candidate has a code).
            let mut c: Vec<(f32, usize, f32, Option<f32>)> = top
                .into_sorted()
                .into_iter()
                .map(|(raw, slot)| {
                    let s = slot as usize;
                    let bit = bq.cosine(raw);
                    let nib = pn.as_deref().and_then(|y| f.nib_cosine_at(y, s));
                    let score = nib
                        .or_else(|| pq.as_deref().filter(|_| f.has_int8()).map(|y| f.int8_cosine_at(y, s)))
                        .unwrap_or(bit);
                    (score, s, bit, nib)
                })
                .collect();
            // The sign-bit estimate is not on the cosine scale (it runs far below it), so a list that mixes
            // promoted and unpromoted texts first maps the estimate onto the cosine scale with a least-squares
            // line through this query's promoted candidates. Too few promoted ones to fit: rank on the estimate.
            //
            // The scores handed back stay on the sign-bit scale, though: the relevance floor is fitted on it
            // (retrieve's `dense_cos` and `dense_match`), and cosine-scale scores clear it for any question, so
            // the node never refused. Once sorted, each score goes back through the same line, inverted: an
            // unpromoted text gets exactly its estimate again, a promoted one the estimate its code implies.
            // The order is the cosine-scale order (the line rises), only the numbers change.
            let mut back: Option<(f64, f64)> = None;
            if pn.is_some() && !(pq.is_some() && f.has_int8()) {
                let pts: Vec<(f64, f64)> = c.iter().filter_map(|x| x.3.map(|n| (x.2 as f64, n as f64))).collect();
                let fit = calibrate(&pts).filter(|&(a, _)| a > 1e-6);
                for x in c.iter_mut() {
                    x.0 = match (x.3, fit) {
                        (Some(n), Some(_)) => n,
                        (None, Some((a, b))) => (a * x.2 as f64 + b) as f32,
                        (_, None) => x.2,
                    };
                }
                back = fit;
            }
            let mut c: Vec<(f32, usize, f32, bool)> = c.into_iter().map(|x| (x.0, x.1, x.2, x.3.is_some())).collect();
            if rescoring {
                c.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
            }
            if let Some((a, b)) = back {
                for x in c.iter_mut() {
                    x.0 = if x.3 { ((x.0 as f64 - b) / a) as f32 } else { x.2 };
                }
            }
            let mut c: Vec<(f32, usize)> = c.into_iter().map(|x| (x.0, x.1)).collect();
            c.truncate(want);
            c.into_iter().map(|(s, slot)| (s, slot, f.owner_of(slot))).collect()
        };
        self.snapshot(|c| {
            let mut slot_of = c.prepare_cached("SELECT slot FROM texts WHERE text_id = ?1")?;
            let mut visible =
                c.prepare_cached("SELECT min(chunk_id) FROM chunks WHERE text_id = ?1 AND level <= ?2")?;
            let mut out = Vec::with_capacity(k);
            for (score, slot, owner) in cands {
                if out.len() >= k {
                    break;
                }
                let s: Option<i64> = slot_of.query_row([owner], |r| r.get(0)).optional()?;
                if s != Some(slot as i64) {
                    continue;
                }
                let chunk: Option<i64> = visible.query_row(params![owner, max_level], |r| r.get(0))?;
                if let Some(chunk_id) = chunk {
                    out.push(VectorHit { chunk_id, text_id: owner, score });
                }
            }
            Ok(out)
        })
    }

    /// The per-band running sums (§9.2), from the current snapshot.
    pub fn band_sums(&self) -> Result<Vec<BandSums>> {
        self.vstore()?;
        self.snapshot(|c| {
            let mut s = c.prepare("SELECT band, cluster_id, n, sum FROM clusters ORDER BY band, cluster_id")?;
            let rows = s.query_map([], |r| {
                Ok(BandSums {
                    band: r.get(0)?,
                    cluster_id: r.get(1)?,
                    n: r.get(2)?,
                    ones: decode_ones(&r.get::<_, Vec<u8>>(3)?),
                })
            })?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    /// The stored codes and level code of a text's slot, for tests and
    /// diagnostics. `None` if the text does not exist in this snapshot.
    #[doc(hidden)]
    pub fn vector_record(&self, text_id: i64) -> Result<Option<(VectorCodes, u32)>> {
        let vs = self.vstore()?;
        let slot: Option<i64> = self
            .prepare_cached("SELECT slot FROM texts WHERE text_id = ?1")?
            .query_row([text_id], |r| r.get(0))
            .optional()?;
        let Some(slot) = slot else { return Ok(None) };
        let f = vs.files.read().map_err(lock_err)?;
        let s = slot as usize;
        if s >= f.capacity() || f.owner_of(s) != text_id {
            return Err(Error::VectorStore(format!("text {text_id} has no record")));
        }
        Ok(Some((VectorCodes { bits: f.bits_of(s), int8: f.int8_of(s) }, f.level_code(s))))
    }
}

/// Test hooks: abort the process at a named point of a write, to simulate a
/// crash there. Unarmed in normal use (one relaxed atomic load per point).
#[doc(hidden)]
pub mod failpoint {
    use std::sync::atomic::{AtomicU8, Ordering};
    static ARMED: AtomicU8 = AtomicU8::new(0);

    /// After the new records are written, before they are synced.
    pub const RECORDS_WRITTEN: u8 = 1;
    /// After the records are synced, just before `COMMIT`.
    pub const BEFORE_COMMIT: u8 = 2;
    /// After `COMMIT`, before the level array is updated.
    pub const AFTER_COMMIT: u8 = 3;

    pub fn arm(point: u8) {
        ARMED.store(point, Ordering::SeqCst);
    }

    #[inline]
    pub(crate) fn hit(point: u8) {
        if ARMED.load(Ordering::Relaxed) == point {
            std::process::abort();
        }
    }
}

#[cfg(test)]
mod calibrate_tests {
    use super::calibrate;

    #[test]
    fn the_line_through_promoted_candidates_maps_the_sign_bit_scale_onto_the_cosine_scale() {
        // cosine = 1.5 * estimate + 0.4
        let pts: Vec<(f64, f64)> =
            (0..10).map(|i| (0.1 + i as f64 * 0.02, 1.5 * (0.1 + i as f64 * 0.02) + 0.4)).collect();
        let (a, b) = calibrate(&pts).unwrap();
        assert!((a - 1.5).abs() < 1e-9 && (b - 0.4).abs() < 1e-9);
    }

    #[test]
    fn too_few_or_identical_points_give_no_line() {
        assert!(calibrate(&[(0.1, 0.5); 7]).is_none());
        assert!(calibrate(&[(0.1, 0.5); 12]).is_none());
    }
}
