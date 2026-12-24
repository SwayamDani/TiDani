//! Open question 1, measured as retrieval quality: what does ranking without
//! per-chunk term frequency cost? nDCG@10 on four BEIR sets with judged
//! queries, for BM25 with exact term frequency, with tf = 1 (what the store
//! computes from FTS5 `detail=none`), and with tf rounded down to a power of
//! two (the "tf bucket" tokens), all with the same idf and length
//! normalisation. The store's own search and Tantivy are run on the same
//! documents as checks.

use crate::cli_arg;
use crate::tantivy_proto::Proto;
use index::*;
use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::sync::Arc;

const K1: f64 = 1.2;
const B: f64 = 0.75;

pub(crate) fn ndcg10(ranked: &[String], qrels: &HashMap<String, i64>) -> f64 {
    let dcg: f64 = ranked
        .iter()
        .take(10)
        .enumerate()
        .map(|(i, d)| {
            let rel = *qrels.get(d).unwrap_or(&0) as f64;
            (2f64.powf(rel) - 1.0) / ((i + 2) as f64).log2()
        })
        .sum();
    let mut rels: Vec<i64> = qrels.values().copied().filter(|&r| r > 0).collect();
    rels.sort_unstable_by(|a, b| b.cmp(a));
    let idcg: f64 =
        rels.iter().take(10).enumerate().map(|(i, &r)| (2f64.powf(r as f64) - 1.0) / ((i + 2) as f64).log2()).sum();
    if idcg == 0.0 {
        0.0
    } else {
        dcg / idcg
    }
}

#[derive(Clone, Copy)]
enum Tf {
    Exact,
    Binary,
    /// tf rounded down to a power of two, capped at 2^n.
    Bucket(u32),
}

pub fn run(args: &[String]) {
    let work = PathBuf::from(cli_arg(args, "--work").expect("--work"));
    std::fs::create_dir_all(&work).unwrap();
    let home = PathBuf::from(std::env::var("HOME").unwrap_or_default());
    let tok = SimpleTokenizer;
    println!(
        "{:9} {:>6} {:>5}  {:>7} {:>7} {:>7} {:>7} {:>7}  {:>7} {:>7}  {:>9}",
        "set", "docs", "qs", "exactTF", "tf=1", "tf<=2", "tf<=4", "tf<=8", "store", "tantivy", "top10 ovl"
    );
    for set in ["scifact", "nfcorpus", "arguana", "fiqa"] {
        let base = home.join("swarm-router-lab/data/beir").join(set).join(set);
        // Documents.
        let mut ids: Vec<String> = Vec::new();
        let mut texts: Vec<String> = Vec::new();
        for line in BufReader::new(std::fs::File::open(base.join("corpus.jsonl")).unwrap()).lines() {
            let v: serde_json::Value = serde_json::from_str(&line.unwrap()).unwrap();
            ids.push(v["_id"].as_str().unwrap().to_string());
            texts.push(format!("{}\n{}", v["title"].as_str().unwrap_or(""), v["text"].as_str().unwrap_or("")));
        }
        let mut postings: HashMap<String, Vec<(u32, u32)>> = HashMap::new();
        let mut lens: Vec<u32> = Vec::with_capacity(texts.len());
        for (d, t) in texts.iter().enumerate() {
            let mut tf: HashMap<String, u32> = HashMap::new();
            let mut len = 0;
            tok.tokenize(t, &mut |x| {
                *tf.entry(x.to_owned()).or_default() += 1;
                len += 1;
            });
            lens.push(len);
            for (term, f) in tf {
                postings.entry(term).or_default().push((d as u32, f));
            }
        }
        let n = texts.len() as f64;
        let avgdl = lens.iter().map(|&l| l as f64).sum::<f64>() / n;
        // Judged queries.
        let mut qrels: HashMap<String, HashMap<String, i64>> = HashMap::new();
        for line in std::fs::read_to_string(base.join("qrels/test.tsv")).unwrap().lines().skip(1) {
            let mut p = line.split('\t');
            let (q, d, s) = (p.next().unwrap(), p.next().unwrap(), p.next().unwrap().parse::<i64>().unwrap());
            qrels.entry(q.to_string()).or_default().insert(d.to_string(), s);
        }
        let mut queries: Vec<(String, String)> = Vec::new();
        for line in BufReader::new(std::fs::File::open(base.join("queries.jsonl")).unwrap()).lines() {
            let v: serde_json::Value = serde_json::from_str(&line.unwrap()).unwrap();
            let id = v["_id"].as_str().unwrap().to_string();
            if qrels.contains_key(&id) {
                queries.push((id, v["text"].as_str().unwrap().to_string()));
            }
        }
        let score = |q: &str, mode: Tf| -> Vec<String> {
            let mut terms = index::tokenize::terms_of(&tok, q);
            terms.sort();
            terms.dedup();
            let mut acc: HashMap<u32, f64> = HashMap::new();
            for t in &terms {
                let Some(pl) = postings.get(t) else { continue };
                let df = pl.len() as f64;
                let idf = (1.0 + (n - df + 0.5) / (df + 0.5)).ln();
                for &(d, f) in pl {
                    let tf = match mode {
                        Tf::Exact => f as f64,
                        Tf::Binary => 1.0,
                        Tf::Bucket(cap) => (1u32 << (31 - f.leading_zeros()).min(cap)) as f64,
                    };
                    let norm = K1 * (1.0 - B + B * lens[d as usize] as f64 / avgdl);
                    *acc.entry(d).or_default() += idf * tf * (K1 + 1.0) / (tf + norm);
                }
            }
            let mut v: Vec<(u32, f64)> = acc.into_iter().collect();
            v.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
            v.into_iter().take(10).map(|(d, _)| ids[d as usize].clone()).collect()
        };
        // The store: one file per document, searched through the crate.
        let db = work.join(format!("rank-{set}.db"));
        for s in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{s}", db.display()));
        }
        let idx = Index::open(&db, Arc::new(SimpleTokenizer), Options::default()).unwrap();
        let src = idx.writer().source("/beir").unwrap();
        let mut w = idx.writer();
        w.transaction(|tx| {
            for (d, t) in texts.iter().enumerate() {
                let u = FileUpdate {
                    source_id: src,
                    rel_path: ids[d].clone(),
                    stat: FileStat { size: t.len() as u64, mtime_ns: 0 },
                    content_hash: content_hash(t.as_bytes()),
                    converter: "text".into(),
                    converter_version: "1".into(),
                    level: 0,
                    store_text: false,
                    chunks: vec![ChunkSpec { start: 0, end: t.len(), unit_kind: 0, unit_ref: None, level: 0, band: 0 }],
                };
                tx.index_file(&idx.prepare(u, t)?)?;
            }
            Ok(())
        })
        .unwrap();
        drop(w);
        // Tantivy over the same terms.
        let p = Proto::create(None);
        {
            let tw = p.writer();
            for (d, t) in texts.iter().enumerate() {
                p.add(&tw, d as u64, 0, &index::tokenize::terms_of(&tok, t).join(" "));
            }
            let mut tw = tw;
            tw.commit().unwrap();
        }
        let reader = p.reader();
        let (mut e, mut b, mut s, mut tv, mut ovl) = (0.0, 0.0, 0.0, 0.0, 0.0);
        let mut k = [0.0f64; 3];
        let r = idx.reader().unwrap();
        for (qid, q) in &queries {
            let rel = &qrels[qid];
            let exact = score(q, Tf::Exact);
            let bin = score(q, Tf::Binary);
            e += ndcg10(&exact, rel);
            b += ndcg10(&bin, rel);
            for (i, cap) in [1u32, 2, 3].into_iter().enumerate() {
                k[i] += ndcg10(&score(q, Tf::Bucket(cap)), rel);
            }
            let hits = r.keyword_search(q, 0, 10).unwrap();
            let store: Vec<String> =
                hits.iter().map(|h| r.chunk_location(h.chunk_id, 0).unwrap().unwrap().rel_path).collect();
            s += ndcg10(&store, rel);
            let tq = index::tokenize::terms_of(&tok, q);
            let th: Vec<String> =
                p.search(&reader, &tq, 0, 10).into_iter().map(|(d, _)| ids[d as usize].clone()).collect();
            tv += ndcg10(&th, rel);
            ovl += exact.iter().filter(|x| bin.contains(x)).count() as f64 / exact.len().max(1) as f64;
        }
        let nq = queries.len() as f64;
        println!(
            "{set:9} {:>6} {:>5}  {:>7.4} {:>7.4} {:>7.4} {:>7.4} {:>7.4}  {:>7.4} {:>7.4}  {:>8.1}%",
            texts.len(),
            queries.len(),
            e / nq,
            b / nq,
            k[0] / nq,
            k[1] / nq,
            k[2] / nq,
            s / nq,
            tv / nq,
            100.0 * ovl / nq
        );
    }
}
