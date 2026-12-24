//! Phase 2 vector measurements (RFC 0002 §3.3, §11):
//!
//! - `vec-recall`: recall@10 and @50 against float32 exact search, on real
//!   embeddings (written by the embedding script, see the README), for
//!   bit-to-bit Hamming, asymmetric bits, and asymmetric bits rescored with
//!   the int8 tier at several N. Uses the crate's own kernels.
//! - `vec-latency`: single-thread scan latency at 10k / 100k / 1M slots with
//!   a level mask excluding half, synthetic codes.
//! - `vec-size`: builds the mixed corpus store with vectors (one
//!   transaction per file) and reports bytes per slot and the whole-store
//!   ratio; then the end-to-end search latency on that store.

use crate::cli_arg;
use crate::corpus;
use crate::gates::{pct, print_sizes, update_for};
use index::vectors::{hamming_similarity, int8_cosine, level_code, scan, sign_code, BitQuery, Projection, TopK};
use index::*;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

const DIM: usize = 384;

fn load_f32(p: &Path) -> Vec<f32> {
    std::fs::read(p)
        .unwrap_or_else(|e| panic!("{}: {e}", p.display()))
        .as_chunks::<4>()
        .0
        .iter()
        .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        .collect()
}

fn loadavg() -> String {
    std::fs::read_to_string("/proc/loadavg")
        .unwrap_or_default()
        .split_whitespace()
        .take(3)
        .collect::<Vec<_>>()
        .join(" ")
}

fn dot(a: &[f32], b: &[f32]) -> f32 {
    let mut s = [0f32; 8];
    for (x, y) in a.as_chunks::<8>().0.iter().zip(b.as_chunks::<8>().0) {
        for k in 0..8 {
            s[k] += x[k] * y[k];
        }
    }
    s.iter().sum()
}

/// Best `k` indices of `scores`, ties to the lower index.
fn top_of(scores: impl Iterator<Item = f32>, k: usize) -> Vec<u32> {
    let mut t = TopK::new(k);
    for (i, s) in scores.enumerate() {
        if s >= t.threshold() {
            t.push(s, i as u32);
        }
    }
    t.into_sorted().into_iter().map(|(_, i)| i).collect()
}

fn overlap(a: &[u32], b: &[u32], k: usize) -> f64 {
    let a = &a[..k.min(a.len())];
    let b = &b[..k.min(b.len())];
    a.iter().filter(|x| b.contains(x)).count() as f64 / k as f64
}

struct Tier {
    name: String,
    proj: Projection,
    codes: Vec<u8>,
}

fn make_tier(name: String, proj: Projection, docs: &[f32]) -> Tier {
    make_tier_q(name, proj, docs, 127)
}

/// Like the int8 tier but with components rounded to `-qmax..=qmax`
/// (qmax 7: 4 bits a dimension). Codes are
/// kept one byte a dimension here; the size that would ship is in the name.
fn make_tier_q(name: String, proj: Projection, docs: &[f32], qmax: i32) -> Tier {
    let d = proj.dims();
    let n = docs.len() / DIM;
    let mut codes = vec![0u8; n * d];
    let mut y = vec![0f32; d];
    for i in 0..n {
        proj.project(&docs[i * DIM..(i + 1) * DIM], &mut y);
        let m = y.iter().fold(0f32, |m, x| m.max(x.abs()));
        let s = if m > 0.0 { qmax as f32 / m } else { 0.0 };
        for (o, x) in codes[i * d..(i + 1) * d].iter_mut().zip(&y) {
            *o = ((x * s).round() as i32).clamp(-qmax, qmax) as i8 as u8;
        }
    }
    Tier { name, proj, codes }
}

/// The extra full-dimension tiers measured beside the int8 ones.
fn low_bit_tiers(docs: &[f32], seed: u64) -> Vec<Tier> {
    // A ternary code scaled the same way was tried and left out: rounding at
    // max/2 zeroes most components, so it measured the scaling, not 2 bits.
    vec![make_tier_q("4-bit 384-dim rotation (192 B)".into(), Projection::new(DIM, DIM, seed), docs, 7)]
}

/// The top `dims` eigenvectors of the (uncentred) second-moment matrix of
/// the vectors at `idx`: the projection that best preserves their dot
/// products. Cyclic Jacobi on the 384x384 matrix, in f64.
fn pca(vecs: &[f32], idx: &[usize], dims: usize) -> Projection {
    let n = DIM;
    let mut a = vec![0f64; n * n];
    for &i in idx {
        let v = &vecs[i * n..(i + 1) * n];
        for r in 0..n {
            let vr = v[r] as f64;
            for c in r..n {
                a[r * n + c] += vr * v[c] as f64;
            }
        }
    }
    for r in 0..n {
        for c in 0..r {
            a[r * n + c] = a[c * n + r];
        }
    }
    let mut e = vec![0f64; n * n];
    for i in 0..n {
        e[i * n + i] = 1.0;
    }
    for _sweep in 0..50 {
        let off: f64 = (0..n)
            .flat_map(|r| (0..n).filter(move |&c| c != r).map(move |c| (r, c)))
            .map(|(r, c)| a[r * n + c] * a[r * n + c])
            .sum();
        if off < 1e-18 {
            break;
        }
        for p in 0..n {
            for q in p + 1..n {
                let apq = a[p * n + q];
                if apq.abs() < 1e-300 {
                    continue;
                }
                let theta = (a[q * n + q] - a[p * n + p]) / (2.0 * apq);
                let t = theta.signum() / (theta.abs() + (theta * theta + 1.0).sqrt());
                let t = if theta == 0.0 { 1.0 } else { t };
                let c = 1.0 / (t * t + 1.0).sqrt();
                let s = t * c;
                for k in 0..n {
                    let akp = a[k * n + p];
                    let akq = a[k * n + q];
                    a[k * n + p] = c * akp - s * akq;
                    a[k * n + q] = s * akp + c * akq;
                }
                for k in 0..n {
                    let apk = a[p * n + k];
                    let aqk = a[q * n + k];
                    a[p * n + k] = c * apk - s * aqk;
                    a[q * n + k] = s * apk + c * aqk;
                }
                for k in 0..n {
                    let ekp = e[k * n + p];
                    let ekq = e[k * n + q];
                    e[k * n + p] = c * ekp - s * ekq;
                    e[k * n + q] = s * ekp + c * ekq;
                }
            }
        }
    }
    let mut order: Vec<usize> = (0..n).collect();
    order.sort_by(|&x, &y| a[y * n + y].total_cmp(&a[x * n + x]));
    let total: f64 = (0..n).map(|i| a[i * n + i]).sum();
    let kept: f64 = order[..dims].iter().map(|&i| a[i * n + i]).sum();
    println!(
        "PCA on {} vectors: top {dims} components hold {:.1}% of the second moment",
        idx.len(),
        100.0 * kept / total
    );
    let rows: Vec<f32> =
        order[..dims].iter().flat_map(|&j| (0..n).map(move |k| (k, j))).map(|(k, j)| e[k * n + j] as f32).collect();
    Projection::from_rows(DIM, dims, rows)
}

/// `vec-recall --emb DIR [--seed S] [--threads T]`
pub fn recall(args: &[String]) {
    let dir = PathBuf::from(cli_arg(args, "--emb").expect("--emb DIR"));
    let seed: u64 = cli_arg(args, "--seed").unwrap_or("1".into()).parse().unwrap();
    let threads: usize = cli_arg(args, "--threads").unwrap_or("6".into()).parse().unwrap();
    let docs = load_f32(&dir.join("docs.f32"));
    let queries = load_f32(&dir.join("queries.f32"));
    let n = docs.len() / DIM;
    let nq = queries.len() / DIM;
    let qset: Vec<String> = std::fs::read_to_string(dir.join("queries.tsv"))
        .unwrap()
        .lines()
        .map(|l| l.split('\t').next().unwrap().to_string())
        .collect();
    assert_eq!(qset.len(), nq);
    let classes: BTreeMap<String, usize> =
        std::fs::read_to_string(dir.join("docs.tsv")).unwrap().lines().fold(BTreeMap::new(), |mut m, l| {
            *m.entry(l.split('\t').next().unwrap().to_string()).or_default() += 1;
            m
        });
    println!("{n} chunks {classes:?}, {nq} queries, dim {DIM}; load {}", loadavg());
    let nb = DIM / 8;
    let mut bits = vec![0u8; n * nb];
    for i in 0..n {
        sign_code(&docs[i * DIM..(i + 1) * DIM], &mut bits[i * nb..(i + 1) * nb]);
    }
    let levels: Vec<u8> = (0..n).flat_map(|_| level_code(0).to_le_bytes()).collect();
    let even: Vec<usize> = (0..n).step_by(2).collect();
    let mut tiers: Vec<Tier> = vec![
        make_tier(
            "int8 128-dim seeded projection (shipped tier, 128 B)".into(),
            Projection::new(DIM, 128, seed),
            &docs,
        ),
        make_tier("int8 128-dim PCA, fit on half the chunks (128 B)".into(), pca(&docs, &even, 128), &docs),
        make_tier("int8 384-dim seeded rotation (384 B)".into(), Projection::new(DIM, DIM, seed), &docs),
    ];
    tiers.extend(low_bit_tiers(&docs, seed));
    let ns = [100usize, 200, 500];
    // Method name -> per query (recall@10, recall@50).
    type Row = (String, Vec<(f64, f64)>);
    let methods: Vec<String> = {
        let mut m = vec!["hamming (bit-to-bit)".to_string(), "asymmetric bits".to_string()];
        for t in &tiers {
            for n in ns {
                m.push(format!("bits + {} rescore N={n}", t.name));
            }
        }
        for n in ns {
            m.push(format!("bits + float32 rescore N={n} (ceiling)"));
        }
        for t in &tiers {
            m.push(format!("{} alone, full scan", t.name));
        }
        m
    };
    let per_query: Vec<Vec<(f64, f64)>> = {
        let chunk = nq.div_ceil(threads);
        let t0 = Instant::now();
        let out = std::thread::scope(|s| {
            let hs: Vec<_> = (0..threads)
                .map(|t| {
                    let (docs, bits, levels, tiers, queries) = (&docs, &bits, &levels, &tiers, &queries);
                    s.spawn(move || {
                        let mut out = Vec::new();
                        for qi in (t * chunk)..((t + 1) * chunk).min(nq) {
                            let q = &queries[qi * DIM..(qi + 1) * DIM];
                            let exact = top_of((0..n).map(|i| dot(q, &docs[i * DIM..(i + 1) * DIM])), 50);
                            let mut qc = vec![0u8; nb];
                            sign_code(q, &mut qc);
                            let ham =
                                top_of((0..n).map(|i| hamming_similarity(&qc, &bits[i * nb..(i + 1) * nb]) as f32), 50);
                            let bq = BitQuery::new(q);
                            let mut top = TopK::new(500);
                            scan(&bq, bits, levels, level_code(0), &mut top);
                            let asym: Vec<u32> = top.into_sorted().into_iter().map(|(_, i)| i).collect();
                            let mut row = vec![
                                (overlap(&ham, &exact, 10), overlap(&ham, &exact, 50)),
                                (overlap(&asym, &exact, 10), overlap(&asym, &exact, 50)),
                            ];
                            let rescore = |n: usize, f: &dyn Fn(u32) -> f32| -> Vec<u32> {
                                let mut c: Vec<(f32, u32)> =
                                    asym[..n.min(asym.len())].iter().map(|&i| (f(i), i)).collect();
                                c.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
                                c.into_iter().map(|(_, i)| i).collect()
                            };
                            let mut ys = Vec::new();
                            for t in tiers {
                                let d = t.proj.dims();
                                let mut y = vec![0f32; d];
                                t.proj.project(q, &mut y);
                                for n in ns {
                                    let r = rescore(n, &|i| {
                                        int8_cosine(&y, &t.codes[i as usize * d..(i as usize + 1) * d])
                                    });
                                    row.push((overlap(&r, &exact, 10), overlap(&r, &exact, 50)));
                                }
                                ys.push(y);
                            }
                            for n in ns {
                                let r = rescore(n, &|i| dot(q, &docs[i as usize * DIM..(i as usize + 1) * DIM]));
                                row.push((overlap(&r, &exact, 10), overlap(&r, &exact, 50)));
                            }
                            for (t, y) in tiers.iter().zip(&ys) {
                                let d = t.proj.dims();
                                let r = top_of((0..n).map(|i| int8_cosine(y, &t.codes[i * d..(i + 1) * d])), 50);
                                row.push((overlap(&r, &exact, 10), overlap(&r, &exact, 50)));
                            }
                            out.push(row);
                        }
                        out
                    })
                })
                .collect();
            hs.into_iter().flat_map(|h| h.join().unwrap()).collect::<Vec<_>>()
        });
        println!("evaluated in {:.0} s", t0.elapsed().as_secs_f64());
        out
    };
    let sets: Vec<String> = {
        let mut s: Vec<String> = qset.clone();
        s.dedup();
        s
    };
    let rows: Vec<Row> =
        methods.iter().enumerate().map(|(m, name)| (name.clone(), per_query.iter().map(|r| r[m]).collect())).collect();
    print!("\n{:58}", "recall vs float32 exact (all queries)");
    println!(" {:>9} {:>9}", "@10", "@50");
    for (name, v) in &rows {
        let a = v.iter().map(|x| x.0).sum::<f64>() / v.len() as f64;
        let b = v.iter().map(|x| x.1).sum::<f64>() / v.len() as f64;
        println!("{name:58} {:>9.4} {:>9.4}", a, b);
    }
    print!("\n{:58}", "recall@10 by query set");
    for s in &sets {
        print!(" {s:>9}");
    }
    println!();
    for (name, v) in &rows {
        print!("{name:58}");
        for s in &sets {
            let xs: Vec<f64> = v.iter().zip(&qset).filter(|(_, q)| *q == s).map(|(x, _)| x.0).collect();
            print!(" {:>9.4}", xs.iter().sum::<f64>() / xs.len() as f64);
        }
        println!();
    }
    println!("load at end {}", loadavg());
}

fn rnd_codes(n: usize, nb: usize, seed: u64) -> Vec<u8> {
    let mut s = seed;
    (0..n * nb)
        .map(|_| {
            s = s.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (s >> 56) as u8
        })
        .collect()
}

/// `vec-latency [--sizes 10000,100000,1000000] [--queries Q] [--repeats R]`
pub fn latency(args: &[String]) {
    let sizes: Vec<usize> = cli_arg(args, "--sizes")
        .unwrap_or("10000,100000,1000000".into())
        .split(',')
        .map(|s| s.parse().unwrap())
        .collect();
    let nq: usize = cli_arg(args, "--queries").unwrap_or("200".into()).parse().unwrap();
    let repeats: usize = cli_arg(args, "--repeats").unwrap_or("3".into()).parse().unwrap();
    let nb = DIM / 8;
    let proj = Projection::new(DIM, 128, 1);
    for &n in &sizes {
        let codes = rnd_codes(n, nb, 7);
        let i8codes = rnd_codes(n, 128, 9);
        // Half the slots at level 1 (excluded at level 0): scattered at
        // random, and in runs of 16 (slots of one file are adjacent).
        let mut s = 3u64;
        let scattered: Vec<u8> = (0..n)
            .flat_map(|_| {
                s = s.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                level_code((s >> 63) as i64).to_le_bytes()
            })
            .collect();
        let runs: Vec<u8> = (0..n).flat_map(|i| level_code(((i / 16) % 2) as i64).to_le_bytes()).collect();
        let all: Vec<u8> = (0..n).flat_map(|_| level_code(0).to_le_bytes()).collect();
        let queries: Vec<Vec<f32>> = (0..nq)
            .map(|q| {
                let mut st = 1000 + q as u64;
                (0..DIM)
                    .map(|_| {
                        st = st.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                        (st >> 40) as f32 / (1u64 << 24) as f32 - 0.5
                    })
                    .collect()
            })
            .collect();
        for (mask_name, levels) in
            [("no mask", &all), ("half masked, scattered", &scattered), ("half masked, runs of 16", &runs)]
        {
            for rescore in [0usize, 200] {
                let mut line = format!(
                    "{n:>8} slots  {mask_name:24} {:14}",
                    if rescore > 0 { "+ int8 N=200" } else { "bits, k=10" }
                );
                for _ in 0..repeats {
                    let mut ms = Vec::with_capacity(nq);
                    for q in &queries {
                        let t = Instant::now();
                        let bq = BitQuery::new(q);
                        let mut top = TopK::new(if rescore > 0 { rescore } else { 10 });
                        scan(&bq, &codes, levels, level_code(0), &mut top);
                        let mut best = top.into_sorted();
                        if rescore > 0 {
                            let mut y = vec![0f32; 128];
                            proj.project(q, &mut y);
                            for b in best.iter_mut() {
                                let i = b.1 as usize;
                                b.0 = int8_cosine(&y, &i8codes[i * 128..(i + 1) * 128]);
                            }
                            best.sort_by(|a, b| b.0.total_cmp(&a.0));
                            best.truncate(10);
                        }
                        std::hint::black_box(&best);
                        ms.push(t.elapsed().as_secs_f64() * 1e3);
                    }
                    line += &format!("  p50 {:7.3} p99 {:7.3}", pct(&mut ms, 0.5), pct(&mut ms, 0.99));
                }
                println!("{line}  ms  (load {})", loadavg());
            }
        }
    }
}

/// A deterministic stand-in vector per text: sizes do not depend on values.
fn fake_vec(text: &str) -> Vec<f32> {
    let mut s = index::hash64(text.as_bytes());
    (0..DIM)
        .map(|_| {
            s = s.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (s >> 40) as f32 / (1u64 << 24) as f32 - 0.5
        })
        .collect()
}

/// `vec-size --corpus DIR --db PATH [--chunks N] [--int8] [--int8-dims D]`
pub fn size(args: &[String]) {
    let dir = PathBuf::from(cli_arg(args, "--corpus").expect("--corpus"));
    let db = PathBuf::from(cli_arg(args, "--db").expect("--db"));
    let n: usize = cli_arg(args, "--chunks").unwrap_or("100000".into()).parse().unwrap();
    let int8_dims: usize = cli_arg(args, "--int8-dims").unwrap_or("128".into()).parse().unwrap();
    let int8 = args.iter().any(|a| a == "--int8" || a == "--int8-dims");
    for suffix in ["", "-wal", "-shm", "-vectors.b1", "-vectors.i8", "-vectors.own", "-vectors.lvl"] {
        let mut s = db.as_os_str().to_owned();
        s.push(suffix);
        let _ = std::fs::remove_file(PathBuf::from(s));
    }
    let cfg = VectorConfig {
        model_id: "BAAI/bge-small-en-v1.5".into(),
        model_rev: "bench".into(),
        dim: DIM,
        int8: int8.then_some(Int8Tier { dims: int8_dims, seed: 1 }),
        hot: None,
    };
    let idx = Index::open(
        &db,
        Arc::new(SimpleTokenizer),
        Options { vectors: Some(cfg), key: crate::bench_key(), ..Options::default() },
    )
    .unwrap();
    let src = idx.writer().source(dir.to_str().unwrap()).unwrap();
    let files = corpus::select(&dir, n);
    println!("load at start {}", loadavg());
    let t0 = Instant::now();
    let (mut tx_ms, mut chunks) = (Vec::new(), 0usize);
    for (class, rel) in &files {
        let f = corpus::load(&dir, *class, rel);
        if f.chunks.is_empty() {
            continue;
        }
        let u = update_for(src, &dir, &f, None);
        let mut p = idx.prepare(u, &f.text).unwrap();
        for i in idx.chunks_needing_vectors(&p).unwrap() {
            let (s, e) = f.chunks[i];
            idx.attach_vector(&mut p, i, &fake_vec(&f.text[s..e])).unwrap();
        }
        let t = Instant::now();
        idx.writer().index_file(&p).unwrap();
        tx_ms.push(t.elapsed().as_secs_f64() * 1e3);
        chunks += f.chunks.len();
    }
    let secs = t0.elapsed().as_secs_f64();
    idx.writer().checkpoint().unwrap();
    println!(
        "ingested {} files, {chunks} chunks in {secs:.1} s; transaction per file p50 {:.2} ms p95 {:.2} ms p99 {:.2} ms (includes the vector fsync)",
        files.len(),
        pct(&mut tx_ms, 0.5),
        pct(&mut tx_ms, 0.95),
        pct(&mut tx_ms, 0.99)
    );
    let r = idx.reader().unwrap();
    let rep = r.size_report().unwrap();
    print_sizes(&rep);
    let vec_parts: u64 = rep.parts.iter().filter(|(k, _)| k.starts_with("vectors.")).map(|(_, v)| v).sum();
    println!(
        "vector files: {vec_parts} bytes for {} distinct texts = {:.1} B/text, {:.1} B/chunk, {:.4}x text",
        rep.texts,
        vec_parts as f64 / rep.texts as f64,
        vec_parts as f64 / rep.chunks as f64,
        vec_parts as f64 / rep.covered_text_bytes as f64
    );
    println!(
        "whole store {:.4}x text (SQLite {:.4}x)",
        rep.total() as f64 / rep.covered_text_bytes as f64,
        (rep.total() - vec_parts) as f64 / rep.covered_text_bytes as f64
    );
    // End-to-end search on this store (levels are hash(path) % 8; level 3
    // sees about half), including the snapshot check of each hit.
    let queries: Vec<Vec<f32>> = (0..200).map(|i| fake_vec(&format!("query {i}"))).collect();
    for rescore in if int8 { vec![0, 200] } else { vec![0] } {
        let mut line = format!("store search k=10 level<=3 rescore={rescore}:");
        for _ in 0..3 {
            let mut ms = Vec::new();
            for q in &queries {
                let t = Instant::now();
                std::hint::black_box(r.vector_search(q, 3, 10, rescore).unwrap());
                ms.push(t.elapsed().as_secs_f64() * 1e3);
            }
            line +=
                &format!("  p50 {:.3} p95 {:.3} p99 {:.3}", pct(&mut ms, 0.5), pct(&mut ms, 0.95), pct(&mut ms, 0.99));
        }
        println!("{line} ms (load {})", loadavg());
    }
}

struct BeirSet {
    docs: Vec<f32>,
    ids: Vec<String>,
    queries: Vec<f32>,
    qids: Vec<String>,
    qrels: HashMap<String, HashMap<String, i64>>,
}

fn load_beir(dir: &Path) -> BeirSet {
    let lines = |f: &str| -> Vec<String> {
        std::fs::read_to_string(dir.join(f)).unwrap().lines().map(str::to_string).collect()
    };
    let mut qrels: HashMap<String, HashMap<String, i64>> = HashMap::new();
    for l in lines("qrels.tsv").iter().skip(1) {
        let p: Vec<&str> = l.split('\t').collect();
        qrels.entry(p[0].to_string()).or_default().insert(p[1].to_string(), p[2].parse().unwrap());
    }
    BeirSet {
        docs: load_f32(&dir.join("docs.f32")),
        ids: lines("docs.ids"),
        queries: load_f32(&dir.join("queries.f32")),
        qids: lines("queries.ids"),
        qrels,
    }
}

/// `vec-judged --beir DIR [--sets scifact,nfcorpus] [--seed S]`: nDCG@10 and
/// recall@10/@100 against the human judgments of BEIR sets (one vector per
/// document), float32 exact search against each compressed method. The
/// PCA projection for one set is fit on the other set's documents.
pub fn judged(args: &[String]) {
    let dir = PathBuf::from(cli_arg(args, "--beir").expect("--beir DIR"));
    let sets: Vec<String> =
        cli_arg(args, "--sets").unwrap_or("scifact,nfcorpus".into()).split(',').map(str::to_string).collect();
    let seed: u64 = cli_arg(args, "--seed").unwrap_or("1".into()).parse().unwrap();
    let data: Vec<BeirSet> = sets.iter().map(|s| load_beir(&dir.join(s))).collect();
    println!("load {}", loadavg());
    for (si, set) in data.iter().enumerate() {
        let other = &data[(si + 1) % data.len()];
        let n = set.docs.len() / DIM;
        let nq = set.queries.len() / DIM;
        let nb = DIM / 8;
        let mut bits = vec![0u8; n * nb];
        for i in 0..n {
            sign_code(&set.docs[i * DIM..(i + 1) * DIM], &mut bits[i * nb..(i + 1) * nb]);
        }
        let levels: Vec<u8> = (0..n).flat_map(|_| level_code(0).to_le_bytes()).collect();
        let on: Vec<usize> = (0..other.docs.len() / DIM).collect();
        let mut tiers = vec![
            make_tier("int8 128-dim seeded projection".into(), Projection::new(DIM, 128, seed), &set.docs),
            make_tier(
                format!("int8 128-dim PCA (fit on {})", sets[(si + 1) % sets.len()]),
                pca(&other.docs, &on, 128),
                &set.docs,
            ),
            make_tier("int8 384-dim seeded rotation".into(), Projection::new(DIM, DIM, seed), &set.docs),
        ];
        tiers.extend(low_bit_tiers(&set.docs, seed));
        let mut names =
            vec!["float32 exact".to_string(), "hamming (bit-to-bit)".to_string(), "asymmetric bits".to_string()];
        for t in &tiers {
            names.push(format!("bits + {} N=200", t.name));
        }
        names.push("bits + float32 rescore N=200".into());
        // Per method: sums of nDCG@10, recall@10, recall@100.
        let mut acc = vec![(0f64, 0f64, 0f64); names.len()];
        let mut counted = 0usize;
        for qi in 0..nq {
            let Some(rel) = set.qrels.get(&set.qids[qi]) else {
                continue;
            };
            let nrel = rel.values().filter(|&&r| r > 0).count();
            if nrel == 0 {
                continue;
            }
            counted += 1;
            let q = &set.queries[qi * DIM..(qi + 1) * DIM];
            let mut lists: Vec<Vec<u32>> = vec![top_of((0..n).map(|i| dot(q, &set.docs[i * DIM..(i + 1) * DIM])), 100)];
            let mut qc = vec![0u8; nb];
            sign_code(q, &mut qc);
            lists.push(top_of((0..n).map(|i| hamming_similarity(&qc, &bits[i * nb..(i + 1) * nb]) as f32), 100));
            let bq = BitQuery::new(q);
            let mut top = TopK::new(200);
            scan(&bq, &bits, &levels, level_code(0), &mut top);
            let asym: Vec<u32> = top.into_sorted().into_iter().map(|(_, i)| i).collect();
            lists.push(asym[..100.min(asym.len())].to_vec());
            let rescore = |f: &dyn Fn(u32) -> f32| -> Vec<u32> {
                let mut c: Vec<(f32, u32)> = asym.iter().map(|&i| (f(i), i)).collect();
                c.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
                c.into_iter().take(100).map(|(_, i)| i).collect()
            };
            for t in &tiers {
                let d = t.proj.dims();
                let mut y = vec![0f32; d];
                t.proj.project(q, &mut y);
                lists.push(rescore(&|i| int8_cosine(&y, &t.codes[i as usize * d..(i as usize + 1) * d])));
            }
            lists.push(rescore(&|i| dot(q, &set.docs[i as usize * DIM..(i as usize + 1) * DIM])));
            for (m, l) in lists.iter().enumerate() {
                let ranked: Vec<String> = l.iter().map(|&i| set.ids[i as usize].clone()).collect();
                let hits = |k: usize| {
                    ranked.iter().take(k).filter(|d| rel.get(*d).copied().unwrap_or(0) > 0).count() as f64 / nrel as f64
                };
                acc[m].0 += crate::rank::ndcg10(&ranked, rel);
                acc[m].1 += hits(10);
                acc[m].2 += hits(100);
            }
        }
        println!(
            "\n{} ({n} documents, {counted} judged queries)  {:>8} {:>8} {:>8}",
            sets[si], "nDCG@10", "R@10", "R@100"
        );
        for (name, a) in names.iter().zip(&acc) {
            let c = counted as f64;
            println!("  {name:58} {:>8.4} {:>8.4} {:>8.4}", a.0 / c, a.1 / c, a.2 / c);
        }
    }
}
