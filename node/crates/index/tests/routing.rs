//! Routing support: per-band codebook clusters, term-string and file-name
//! scans, filter counters.

mod common;
use common::vec::*;
use common::*;
use index::*;
use std::collections::BTreeMap;

fn env() -> Env {
    Env::with_options(opts(false))
}

/// Writes `rel` with one chunk per paragraph, chunk `i` in band `paras[i].1`
/// (its level is the band).
fn put(e: &Env, rel: &str, paras: &[(String, u8)]) -> FileId {
    let text = paras.iter().map(|p| p.0.as_str()).collect::<Vec<_>>().join("\n\n");
    let (mut u, t) = e.write_file(rel, &text, 0);
    for (c, (_, b)) in u.chunks.iter_mut().zip(paras) {
        c.band = *b;
        c.level = *b as i64;
    }
    index_with_vectors(&e.idx, u, &t).unwrap()
}

fn p(t: &str, b: u8) -> (String, u8) {
    (t.to_string(), b)
}

type Sums = BTreeMap<(u8, i64), (i64, Vec<u32>)>;

/// Recomputes the sums from every chunk's code and the stored codebooks.
fn offline(e: &Env) -> Sums {
    let r = e.idx.reader().unwrap();
    let books: Vec<Vec<(i64, Vec<i8>)>> = (0..8).map(|b| r.codebook(b).unwrap()).collect();
    let mut out: Sums = BTreeMap::new();
    r.chunk_codes(|_, band, _, code| {
        let cl = assign(code, &books[band as usize]);
        let s = out.entry((band, cl)).or_insert_with(|| (0, vec![0; DIM]));
        s.0 += 1;
        for (d, o) in s.1.iter_mut().enumerate() {
            *o += (code[d / 8] >> (d % 8) & 1) as u32;
        }
    })
    .unwrap();
    out
}

fn check_sums(e: &Env) {
    let want = offline(e);
    let r = e.idx.reader().unwrap();
    let sums = r.band_sums().unwrap();
    let got: Sums = sums.iter().map(|s| ((s.band, s.cluster_id), (s.n, s.ones.clone()))).collect();
    assert_eq!(got, want, "sums differ from the offline recomputation");
    for s in &sums {
        let c = s.centroid();
        for (d, x) in c.iter().enumerate() {
            let m = 2.0 * want[&(s.band, s.cluster_id)].1[d] as f32 / s.n as f32 - 1.0;
            assert!((x - m).abs() < 1e-6);
        }
    }
    // Merged band totals equal the sums of the parts.
    for band in 0..8u8 {
        let parts: Vec<BandSums> = sums.iter().filter(|s| s.band == band).cloned().collect();
        if let Some(m) = BandSums::merge(&parts) {
            assert_eq!(m.n, parts.iter().map(|s| s.n).sum::<i64>());
        }
    }
}

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

fn random_paras(r: &mut Rng, f: usize, v: u64) -> Vec<(String, u8)> {
    let n = 1 + r.below(6) as usize;
    (0..n)
        .map(|i| {
            let band = [1u8, 3, 5][r.below(3) as usize];
            let text = if r.below(3) == 0 {
                format!("shared paragraph number {}", r.below(12))
            } else {
                format!("unique file {f} para {i} version {v} {}", r.next())
            };
            (text, band)
        })
        .collect()
}

fn run_ops(e: &Env, r: &mut Rng, ids: &mut BTreeMap<usize, FileId>, n: usize, v: u64) {
    for step in 0..n {
        let f = r.below(24) as usize;
        let rel = format!("f{f}.md");
        match r.below(3) {
            0 if ids.contains_key(&f) => {
                let id = ids.remove(&f).unwrap();
                assert!(e.idx.writer().delete_file(id).unwrap());
            }
            _ => {
                let paras = random_paras(r, f, v * 1000 + step as u64);
                ids.insert(f, put(e, &rel, &paras));
            }
        }
        if step % 8 == 0 {
            check_sums(e);
        }
    }
    check_sums(e);
}

#[test]
fn sums_equal_offline_recomputation_through_edits_and_reclusters() {
    let e = env();
    let mut r = Rng(7);
    let mut ids = BTreeMap::new();
    run_ops(&e, &mut r, &mut ids, 60, 0);
    // No codebook yet: cluster 0 only.
    assert!(e.idx.reader().unwrap().band_sums().unwrap().iter().all(|s| s.cluster_id == 0));
    let mut any4 = false;
    for band in [1u8, 3, 5] {
        let rc = e.idx.recluster(band, 4, 99).unwrap();
        any4 |= rc.k == 4;
        assert!(rc.changed == (rc.k > 0));
        let rd = e.idx.reader().unwrap();
        assert_eq!(rd.clustered_n(band).unwrap(), Some(rc.chunks as i64));
        assert_eq!(rd.codebook(band).unwrap().len(), rc.k);
    }
    assert!(any4, "some band must have enough chunks for k = 4");
    check_sums(&e);
    run_ops(&e, &mut r, &mut ids, 80, 1);
    // Another k.
    for band in [1u8, 3, 5] {
        e.idx.recluster(band, 3, 5).unwrap();
    }
    check_sums(&e);
    run_ops(&e, &mut r, &mut ids, 60, 2);
    // Removing the codebook folds everything back into cluster 0.
    e.idx.recluster(3, 1, 0).unwrap();
    check_sums(&e);
    assert!(e.idx.reader().unwrap().band_sums().unwrap().iter().filter(|s| s.band == 3).all(|s| s.cluster_id == 0));
    for (_, id) in std::mem::take(&mut ids) {
        e.idx.writer().delete_file(id).unwrap();
    }
    assert!(e.idx.reader().unwrap().band_sums().unwrap().is_empty());
    check_consistency(&e.db_path());
}

#[test]
fn a_chunk_changes_only_its_own_band() {
    let e = env();
    put(&e, "a.md", &[p("alpha one", 1), p("alpha two", 1), p("alpha three", 2)]);
    let before = e.idx.reader().unwrap().band_sums().unwrap();
    put(&e, "b.md", &[p("beta five", 5)]);
    let after = e.idx.reader().unwrap().band_sums().unwrap();
    let rows =
        |v: &[BandSums], keep: bool| -> Vec<BandSums> { v.iter().filter(|s| (s.band == 5) == keep).cloned().collect() };
    assert_eq!(rows(&before, false), rows(&after, false));
    assert_eq!(rows(&after, true).len(), 1);
    assert_eq!(rows(&after, true)[0].n, 1);
}

#[test]
fn term_strings_are_reported_per_band() {
    let e = env();
    let lo = put(&e, "lo.md", &[p("sharedword in a paragraph", 1)]);
    put(&e, "hi.md", &[p("sharedword in a paragraph", 5), p("zebraterm only here", 5)]);
    let scan = || {
        let mut m: BTreeMap<String, Vec<u8>> = BTreeMap::new();
        e.idx
            .reader()
            .unwrap()
            .scan_band_term_strings(100, &|_| true, |t, b, _| m.entry(t.into()).or_default().push(b))
            .unwrap();
        m
    };
    let m = scan();
    assert_eq!(m["zebraterm"], vec![5]);
    let mut s = m["sharedword"].clone();
    s.sort();
    assert_eq!(s, vec![1, 5]);
    e.idx.writer().delete_file(lo).unwrap();
    assert_eq!(scan()["sharedword"], vec![5]);
    // The hash form agrees with the string form.
    let mut n = 0;
    e.idx.reader().unwrap().scan_band_terms(100, &|_| true, |_, _, _| n += 1).unwrap();
    assert_eq!(n, scan().values().map(Vec::len).sum::<usize>());
}

#[test]
fn file_names_belong_to_the_lowest_band() {
    let e = env();
    put(&e, "mixed.md", &[p("high chunk first", 5), p("low chunk second", 2)]);
    put(&e, "plain.md", &[p("plain chunk", 4)]);
    let names = |e: &Env| {
        let mut m = BTreeMap::new();
        e.idx
            .reader()
            .unwrap()
            .file_names_by_band(|n, b| {
                m.insert(n.to_string(), b);
            })
            .unwrap();
        m
    };
    let m = names(&e);
    assert_eq!(m["mixed.md"], 2);
    assert_eq!(m["plain.md"], 4);
    put(&e, "mixed.md", &[p("high chunk first", 5), p("another high chunk", 6)]);
    assert_eq!(names(&e)["mixed.md"], 5);
}

#[test]
fn filter_counters_count_and_consume() {
    let e = env();
    let r = || e.idx.reader().unwrap().filter_counters().unwrap();
    assert_eq!(r(), (0, 0));
    let id = put(&e, "a.md", &[p("one", 1), p("two", 1), p("three", 1)]);
    assert_eq!(r(), (3, 0));
    assert_eq!(e.idx.reader().unwrap().chunk_total().unwrap(), 3);
    put(&e, "a.md", &[p("one", 1), p("four", 1)]);
    assert_eq!(r(), (3 + 2 + 3, 3));
    e.idx.writer().delete_file(id).unwrap();
    assert_eq!(r(), (10, 5));
    e.idx.consume_filter_counters(4, 2).unwrap();
    assert_eq!(r(), (6, 3));
}

#[test]
fn recluster_is_deterministic() {
    let build = || {
        let e = env();
        let mut r = Rng(3);
        let mut ids = BTreeMap::new();
        run_ops(&e, &mut r, &mut ids, 50, 0);
        e
    };
    let (a, b) = (build(), build());
    let ra = a.idx.recluster(3, 4, 11).unwrap();
    let rb = b.idx.recluster(3, 4, 11).unwrap();
    assert_eq!(ra, rb);
    assert_eq!(a.idx.reader().unwrap().codebook(3).unwrap(), b.idx.reader().unwrap().codebook(3).unwrap());
    assert!(!a.idx.recluster(3, 4, 11).unwrap().changed);
}

#[test]
fn prepared_file_exposes_its_terms() {
    let e = env();
    let (u, t) = e.write_file("a.md", "Alpha beta\n\ngamma", 0);
    let p = e.idx.prepare(u, &t).unwrap();
    let v: Vec<_> = p.chunk_terms().map(|(b, l, t)| (b, l, t.to_vec())).collect();
    assert_eq!(v.len(), 2);
    assert_eq!(v[0].2, vec!["alpha".to_string(), "beta".to_string()]);
}

#[test]
fn band_levels_report_level_bounds() {
    let e = env();
    assert!(e.idx.reader().unwrap().band_levels().unwrap().is_empty());
    let (mut u, t) = e.write_file("a.md", "one\n\ntwo\n\nthree", 0);
    for (c, (b, l)) in u.chunks.iter_mut().zip([(2u8, 3i64), (2, 5), (4, 7)]) {
        c.band = b;
        c.level = l;
    }
    index_with_vectors(&e.idx, u, &t).unwrap();
    let v = e.idx.reader().unwrap().band_levels().unwrap();
    assert_eq!(
        v,
        vec![
            BandLevels { band: 2, min_level: 3, max_level: 5, chunks: 2 },
            BandLevels { band: 4, min_level: 7, max_level: 7, chunks: 1 },
        ]
    );
}
