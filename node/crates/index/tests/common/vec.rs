//! Vector test helpers: deterministic vectors per text, indexing with
//! vectors, an independent model of what the index should hold, and a
//! brute-force search to compare against.

use index::vectors::{int8_cosine, level_code, sign_code, BitQuery, Projection};
use index::*;
use std::collections::BTreeMap;
use std::path::Path;

pub const DIM: usize = 64;
pub const TIER: Int8Tier = Int8Tier { dims: 16, seed: 42 };

pub fn cfg(int8: bool) -> VectorConfig {
    VectorConfig {
        model_id: "test-model".into(),
        model_rev: "1".into(),
        dim: DIM,
        int8: int8.then_some(TIER),
        hot: None,
    }
}

pub fn opts(int8: bool) -> Options {
    Options { vectors: Some(cfg(int8)), key: super::test_key(), ..Options::default() }
}

fn splitmix(s: &mut u64) -> u64 {
    *s = s.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *s;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

pub fn seeded_vec(mut s: u64, dim: usize) -> Vec<f32> {
    (0..dim)
        .map(|_| {
            let a = (splitmix(&mut s) >> 11) as f32 / (1u64 << 53) as f32;
            let b = (splitmix(&mut s) >> 11) as f32 / (1u64 << 53) as f32;
            a + b - 1.0
        })
        .collect()
}

/// The "embedding" of a text in tests: a pseudo-random vector seeded by it.
pub fn vec_of(text: &str) -> Vec<f32> {
    seeded_vec(index::hash64(text.as_bytes()), DIM)
}

/// Prepares `u`, attaches a vector to every chunk whose text is new, writes.
pub fn index_with_vectors(idx: &Index, u: FileUpdate, text: &str) -> Result<FileId> {
    let mut p = idx.prepare(u, text)?;
    for i in idx.chunks_needing_vectors(&p)? {
        let c = &p.update().chunks[i];
        let v = vec_of(&text[c.start..c.end]);
        idx.attach_vector(&mut p, i, &v)?;
    }
    idx.writer().index_file(&p)
}

/// One chunk as stored.
#[derive(Debug, Clone)]
pub struct ChunkRow {
    pub chunk_id: i64,
    pub rel_path: String,
    pub unit_ref: Option<String>,
    pub ordinal: i64,
    pub start: usize,
    pub end: usize,
    pub level: i64,
    pub band: u8,
    pub text_id: i64,
}

/// A distinct text and the chunks that use it.
#[derive(Debug, Clone)]
pub struct Live {
    pub text: String,
    pub text_id: i64,
    pub chunks: Vec<ChunkRow>,
}

impl Live {
    pub fn min_level(&self) -> i64 {
        self.chunks.iter().map(|c| c.level).min().unwrap()
    }
    /// The chunk a caller at `level` sees the text through.
    pub fn visible_chunk(&self, level: i64) -> Option<i64> {
        self.chunks.iter().filter(|c| c.level <= level).map(|c| c.chunk_id).min()
    }
}

/// Every live text, its content recovered by `text_of` from its chunk.
pub fn live_texts(db: &Path, text_of: &dyn Fn(&ChunkRow) -> String) -> Vec<Live> {
    let c = super::open_db(db);
    let mut s = c
        .prepare(
            "SELECT c.chunk_id, f.rel_path, c.unit_ref, c.ordinal, c.start, c.end, c.level, c.band, c.text_id
             FROM chunks c JOIN files f USING (file_id) ORDER BY c.chunk_id",
        )
        .unwrap();
    let rows: Vec<ChunkRow> = s
        .query_map([], |r| {
            Ok(ChunkRow {
                chunk_id: r.get(0)?,
                rel_path: r.get(1)?,
                unit_ref: r.get(2)?,
                ordinal: r.get(3)?,
                start: r.get::<_, i64>(4)? as usize,
                end: r.get::<_, i64>(5)? as usize,
                level: r.get(6)?,
                band: r.get(7)?,
                text_id: r.get(8)?,
            })
        })
        .unwrap()
        .map(|r| r.unwrap())
        .collect();
    let mut by_text: BTreeMap<i64, Live> = BTreeMap::new();
    for row in rows {
        let text = text_of(&row);
        let e = by_text.entry(row.text_id).or_insert_with(|| Live {
            text: text.clone(),
            text_id: row.text_id,
            chunks: Vec::new(),
        });
        assert_eq!(e.text, text, "chunks sharing text {} differ", row.text_id);
        e.chunks.push(row);
    }
    by_text.into_values().collect()
}

/// Every live text's record holds its own vector's codes, its slot's level
/// is the lowest level of its chunks, and the band sums equal a
/// recomputation from the chunks.
pub fn check_vectors(idx: &Index, live: &[Live]) {
    let r = idx.reader().unwrap();
    for l in live {
        let (codes, lvl) = r.vector_record(l.text_id).unwrap().unwrap_or_else(|| panic!("text {} missing", l.text_id));
        assert_eq!(codes, idx.encode_vector(&vec_of(&l.text)).unwrap(), "text {} holds another vector", l.text_id);
        assert_eq!(lvl, level_code(l.min_level()), "text {} slot level", l.text_id);
    }
    let mut want: BTreeMap<u8, (i64, Vec<u32>)> = BTreeMap::new();
    for l in live {
        let mut code = vec![0u8; DIM / 8];
        sign_code(&vec_of(&l.text), &mut code);
        for c in &l.chunks {
            let e = want.entry(c.band).or_insert_with(|| (0, vec![0; DIM]));
            e.0 += 1;
            for d in 0..DIM {
                e.1[d] += (code[d / 8] >> (d % 8) & 1) as u32;
            }
        }
    }
    let got: BTreeMap<u8, (i64, Vec<u32>)> = r
        .band_sums()
        .unwrap()
        .into_iter()
        .map(|b| {
            assert_eq!(b.cluster_id, 0);
            (b.band, (b.n, b.ones))
        })
        .collect();
    assert_eq!(got, want, "band sums");
}

/// Brute-force search over `live`: (text, score), best first.
pub fn reference(live: &[Live], q: &[f32], level: i64, k: usize, rescore: usize) -> Vec<(String, f32)> {
    let bq = BitQuery::new(q);
    let mut scored: Vec<(f32, &Live)> = live
        .iter()
        .filter(|l| l.min_level() <= level)
        .map(|l| {
            let mut code = vec![0u8; DIM / 8];
            sign_code(&vec_of(&l.text), &mut code);
            (bq.score_raw(&code), l)
        })
        .collect();
    scored.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.text.cmp(&b.1.text)));
    let out: Vec<(String, f32)> = if rescore > 0 {
        let p = Projection::new(DIM, TIER.dims, TIER.seed);
        let mut y = vec![0f32; TIER.dims];
        p.project(q, &mut y);
        scored.truncate(rescore.max(k + 8));
        let mut r: Vec<(String, f32)> = scored
            .iter()
            .map(|(_, l)| {
                let mut c = vec![0i8; TIER.dims];
                p.int8_code(&vec_of(&l.text), &mut c);
                let b: Vec<u8> = c.iter().map(|x| *x as u8).collect();
                (l.text.clone(), int8_cosine(&y, &b))
            })
            .collect();
        r.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
        r
    } else {
        scored.iter().map(|(s, l)| (l.text.clone(), bq.cosine(*s))).collect()
    };
    out.into_iter().take(k).collect()
}

/// The store's search as (text, score), with each hit's chunk checked to be
/// the oldest one visible at `level`.
pub fn actual(idx: &Index, live: &[Live], q: &[f32], level: i64, k: usize, rescore: usize) -> Vec<(String, f32)> {
    let hits = idx.reader().unwrap().vector_search(q, level, k, rescore).unwrap();
    let mut out: Vec<(String, f32)> = hits
        .iter()
        .map(|h| {
            let l = live
                .iter()
                .find(|l| l.text_id == h.text_id)
                .unwrap_or_else(|| panic!("hit on dead text {}", h.text_id));
            assert!(l.min_level() <= level, "level {level} sees text {} (lowest level {})", h.text_id, l.min_level());
            assert_eq!(Some(h.chunk_id), l.visible_chunk(level), "hit's chunk");
            (l.text.clone(), h.score)
        })
        .collect();
    // Equal scores may come in either order.
    out.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
    out
}

pub fn assert_search_matches(idx: &Index, live: &[Live], rescore_tier: bool, queries: u64) {
    for qs in 0..queries {
        let q = seeded_vec(0xC0FFEE + qs, DIM);
        for level in [-1, 0, 1, 2, 3, 5, 100] {
            for (k, rescore) in [(5, 0), (20, 0)]
                .into_iter()
                .chain(rescore_tier.then_some((5, 12)))
                .chain(rescore_tier.then_some((10, 40)))
            {
                assert_eq!(
                    actual(idx, live, &q, level, k, rescore),
                    reference(live, &q, level, k, rescore),
                    "query {qs} level {level} k {k} rescore {rescore}"
                );
            }
        }
    }
}
