//! Measurement binary for the retrieve crate (not shipped).
//!
//! ```text
//! retrieve-bench build --beir-root R --set scifact --work W --model-dir M [--threads 2] [--budget 400]
//!     Writes each BEIR document as a file (title, blank line, text), chunks it
//!     with the ingest chunker at --budget model tokens, embeds every chunk
//!     with the int8 model (vectors cached in W/doc-vectors.bin, resumable),
//!     indexes it with sign-bit vectors, and embeds the evaluation questions
//!     (W/query-vectors.bin).
//! retrieve-bench eval --beir-root R --set scifact --work W --model-dir M [--out W/report.json]
//!     Fusion, bits against float32, the exact tier, and the floor: fitted
//!     on the train split, reported on the test split.
//! retrieve-bench hot --beir-root R --set scifact --work W --model-dir M --hot [--out W/hot.json]
//!     The hot tier (RFC 0002 §3.9): build with `--hot` first. Scores the test questions with sign bits
//!     only (tier off), promotes the files the top-10 of each question returned, scores again (tier on).
//! retrieve-bench dump --beir-root R --set scifact --work W --model-dir M [--split test]
//!         [--depth 50] [--max-questions N] [--out W/dump.jsonl]
//!     For the reranker in the loop (RFC 0002 decisions 6 and 9): per question of
//!     the split, the fused top --depth texts (default fusion and exact policy)
//!     for every combination of keyword term counts (tf1 = the store's own BM25,
//!     tf counted once per text; exact = true counts; bucket4 = counts rounded
//!     down to a power of two, at most 4; the in-memory BM25 uses the store's
//!     idf, k1, b and lengths) and vector tier (bits = the store's sign-bit scan;
//!     q4 = 4-bit codes of all 384 dims, per-dimension uniform over the corpus's
//!     range, asymmetric; f32 = exact float32). One JSON line per question;
//!     W/dump-texts.jsonl holds the text of every listed text id (for the
//!     reranker), W/dump-meta.json the check that in-memory tf1 matches the store.
//! ```
//!
//! Unanswerable questions (constructed, deterministic): FiQA questions
//! (finance; calibration and evaluation halves), pseudo-word strings
//! (calibration and evaluation halves), NFCorpus questions (nutrition and
//! medicine: same broad domain, labels uncertain, evaluation only) and word
//! salad drawn from SciFact's own question vocabulary (evaluation only).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, missing_docs)]

use index::{Index, Options as IndexOptions, VectorConfig};
use ingest::chunker::{Chunker, ChunkerConfig};
use ingest::document::{self, Format};
use ingest::tokens::EmbedderCounter;
use retrieve::floor::{choose_floor, fit_logistic, refusal_pr, FULL_MASK, KEYWORD_ONLY_MASK};
use retrieve::fusion::fuse;
use retrieve::*;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

const DIM: usize = 384;

fn arg(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1).cloned())
}

fn req(args: &[String], name: &str) -> String {
    arg(args, name).unwrap_or_else(|| panic!("missing {name}"))
}

fn key(text: &str) -> u64 {
    index::hash64(text.as_bytes())
}

// ---------------------------------------------------------------- caches

/// Append-only cache of (key, 384 f32) records.
struct VecCache {
    map: HashMap<u64, Vec<f32>>,
    out: BufWriter<File>,
}

impl VecCache {
    fn open(path: &Path) -> VecCache {
        let mut map = HashMap::new();
        if let Ok(mut f) = File::open(path) {
            let mut buf = Vec::new();
            f.read_to_end(&mut buf).unwrap();
            let rec = 8 + DIM * 4;
            let whole = buf.len() / rec * rec; // a torn last record is dropped
            for r in buf[..whole].chunks_exact(rec) {
                let k = u64::from_le_bytes(r[..8].try_into().unwrap());
                let v: Vec<f32> = r[8..].as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect();
                map.insert(k, v);
            }
            if whole != buf.len() {
                let f = fs::OpenOptions::new().write(true).open(path).unwrap();
                f.set_len(whole as u64).unwrap();
            }
        }
        let out = BufWriter::new(fs::OpenOptions::new().create(true).append(true).open(path).unwrap());
        VecCache { map, out }
    }
    fn put(&mut self, k: u64, v: &[f32]) {
        assert_eq!(v.len(), DIM);
        self.out.write_all(&k.to_le_bytes()).unwrap();
        for x in v {
            self.out.write_all(&x.to_le_bytes()).unwrap();
        }
        self.map.insert(k, v.to_vec());
    }
    fn flush(&mut self) {
        self.out.flush().unwrap();
    }
}

// ---------------------------------------------------------------- data

struct Doc {
    id: String,
    text: String,
}

fn read_jsonl(path: &Path) -> Vec<Value> {
    BufReader::new(File::open(path).unwrap_or_else(|e| panic!("{}: {e}", path.display())))
        .lines()
        .map(|l| serde_json::from_str(&l.unwrap()).unwrap())
        .collect()
}

fn corpus(root: &Path, set: &str) -> Vec<Doc> {
    read_jsonl(&root.join(set).join(set).join("corpus.jsonl"))
        .into_iter()
        .map(|v| {
            let id = v["_id"].as_str().unwrap().to_string();
            let title = v["title"].as_str().unwrap_or("").trim().to_string();
            let body = v["text"].as_str().unwrap_or("").trim().to_string();
            let text = if title.is_empty() { format!("{body}\n") } else { format!("{title}\n\n{body}\n") };
            Doc { id, text }
        })
        .collect()
}

fn rel_of(id: &str) -> String {
    let safe: String = id.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' }).collect();
    format!("{safe}.txt")
}

fn queries(root: &Path, set: &str) -> Vec<(String, String)> {
    read_jsonl(&root.join(set).join(set).join("queries.jsonl"))
        .into_iter()
        .map(|v| (v["_id"].as_str().unwrap().to_string(), v["text"].as_str().unwrap().to_string()))
        .collect()
}

fn qrels(root: &Path, set: &str, split: &str) -> BTreeMap<String, HashMap<String, f64>> {
    let mut out: BTreeMap<String, HashMap<String, f64>> = BTreeMap::new();
    let p = root.join(set).join(set).join("qrels").join(format!("{split}.tsv"));
    for (i, l) in BufReader::new(File::open(p).unwrap()).lines().enumerate() {
        let l = l.unwrap();
        if i == 0 || l.trim().is_empty() {
            continue;
        }
        let f: Vec<&str> = l.split('\t').collect();
        let g: f64 = f[2].trim().parse().unwrap();
        if g > 0.0 {
            out.entry(f[0].into()).or_default().insert(f[1].into(), g);
        }
    }
    out
}

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

/// Unanswerable question sets: (name, calibration part, evaluation part).
fn unanswerable(root: &Path, scifact_queries: &[(String, String)]) -> Vec<(String, Vec<String>, Vec<String>)> {
    let fiqa: Vec<String> = queries(root, "fiqa").into_iter().take(600).map(|q| q.1).collect();
    let (mut fc, mut fe) = (Vec::new(), Vec::new());
    for (i, q) in fiqa.into_iter().enumerate() {
        if i % 2 == 0 {
            fc.push(q)
        } else {
            fe.push(q)
        }
    }
    let mut rng = Rng(0x5eed_2026_1114);
    let (cons, vow) = (b"bcdfghjklmnprstvwz", b"aeiou");
    let mut pseudo = Vec::new();
    for _ in 0..200 {
        let words = 3 + rng.below(4);
        let mut q = Vec::new();
        for _ in 0..words {
            let len = 4 + rng.below(6);
            let w: String =
                (0..len)
                    .map(|j| {
                        if j % 2 == 0 {
                            cons[rng.below(cons.len())] as char
                        } else {
                            vow[rng.below(vow.len())] as char
                        }
                    })
                    .collect();
            q.push(w);
        }
        pseudo.push(q.join(" "));
    }
    let (pc, pe) = (pseudo[..100].to_vec(), pseudo[100..].to_vec());
    let nf: Vec<String> = queries(root, "nfcorpus").into_iter().take(300).map(|q| q.1).collect();
    let mut vocab: Vec<String> = scifact_queries
        .iter()
        .flat_map(|q| q.1.split_whitespace().map(|w| w.trim_matches(|c: char| !c.is_alphanumeric()).to_lowercase()))
        .filter(|w| w.len() > 3)
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    vocab.sort();
    let salad: Vec<String> = (0..200)
        .map(|_| {
            let n = 5 + rng.below(4);
            (0..n).map(|_| vocab[rng.below(vocab.len())].clone()).collect::<Vec<_>>().join(" ")
        })
        .collect();
    vec![
        ("fiqa".into(), fc, fe),
        ("pseudo_words".into(), pc, pe),
        ("nfcorpus".into(), Vec::new(), nf),
        ("word_salad".into(), Vec::new(), salad),
    ]
}

fn load_embedder(args: &[String]) -> embed::Embedder {
    let threads: usize = arg(args, "--threads").map_or(2, |s| s.parse().unwrap());
    let mut o = embed::Options::new(threads);
    o.variant = embed::Variant::Int8;
    embed::Embedder::load(req(args, "--model-dir"), o).unwrap()
}

fn index_options(e: &embed::Embedder, hot: bool) -> IndexOptions {
    IndexOptions {
        vectors: Some(VectorConfig {
            model_id: e.identity().id.clone(),
            model_rev: e.identity().rev_string(),
            dim: DIM,
            int8: None,
            hot: hot.then_some(index::HotTier { seed: 7, max_slots: 1_000_000, max_file_slots: 100_000 }),
        }),
        ..IndexOptions::default()
    }
}

// ---------------------------------------------------------------- build

fn build(args: &[String]) {
    let root = PathBuf::from(req(args, "--beir-root"));
    let set = req(args, "--set");
    let work = PathBuf::from(req(args, "--work"));
    let budget: usize = arg(args, "--budget").map_or(400, |s| s.parse().unwrap());
    let files = work.join("files");
    fs::create_dir_all(&files).unwrap();
    let e = load_embedder(args);
    eprintln!("model {}", e.identity());
    let counter = EmbedderCounter::new(&e).unwrap().assume_additive(true);
    let chunker = Chunker::new(ChunkerConfig::with_budget(budget), &counter).unwrap();
    let docs = corpus(&root, &set);
    let mut cache = VecCache::open(&work.join("doc-vectors.bin"));
    eprintln!("{} documents, {} cached vectors", docs.len(), cache.map.len());

    // Chunk, embed (resumable), and remember the plan per document.
    let mut plan: Vec<(String, Vec<(ingest::chunker::Chunk, u64)>)> = Vec::new();
    let mut chunks_tsv = BufWriter::new(File::create(work.join("chunks.tsv")).unwrap());
    let (mut n, mut fresh, t0) = (0usize, 0usize, Instant::now());
    for d in &docs {
        let rel = rel_of(&d.id);
        let path = files.join(&rel);
        if fs::read_to_string(&path).ok().as_deref() != Some(&d.text) {
            fs::write(&path, &d.text).unwrap();
        }
        let mut cs = Vec::new();
        for c in chunker.chunks(&d.text, document::parse(&d.text, &Format::for_path(Path::new(&rel)))) {
            let c = c.unwrap();
            let et = chunker.embed_text(&c, &d.text).unwrap();
            let k = key(&et);
            if !cache.map.contains_key(&k) {
                let v = e.embed_documents(&[et.as_ref()]).unwrap().remove(0);
                cache.put(k, &v);
                fresh += 1;
                if fresh % 100 == 0 {
                    cache.flush();
                    let rate = fresh as f64 / t0.elapsed().as_secs_f64();
                    eprintln!("embedded {fresh} new chunks ({rate:.1}/s), at document {}/{}", plan.len(), docs.len());
                }
            }
            writeln!(chunks_tsv, "{rel}\t{}\t{k}\t{}", c.ordinal, c.tokens).unwrap();
            cs.push((c, k));
            n += 1;
        }
        plan.push((rel, cs));
    }
    cache.flush();
    chunks_tsv.flush().unwrap();
    eprintln!("{n} chunks ({fresh} embedded now) in {:.0} s", t0.elapsed().as_secs_f64());

    // Index.
    let db = work.join("index.db");
    for suffix in ["", "-wal", "-shm", "-vectors.b1", "-vectors.own", "-vectors.lvl", "-vectors.i4"] {
        let _ = fs::remove_file(format!("{}{suffix}", db.display()));
    }
    let idx =
        Index::open(&db, Arc::new(SharedTokenizer::default()), index_options(&e, args.iter().any(|a| a == "--hot")))
            .unwrap();
    let src = idx.writer().source(files.to_str().unwrap()).unwrap();
    let t1 = Instant::now();
    for (rel, cs) in &plan {
        let path = files.join(rel);
        let text = fs::read_to_string(&path).unwrap();
        let update = index::FileUpdate {
            source_id: src,
            rel_path: rel.clone(),
            stat: index::stat_path(&path).unwrap(),
            content_hash: index::content_hash(text.as_bytes()),
            converter: "text".into(),
            converter_version: "1".into(),
            level: 0,
            store_text: false,
            chunks: cs.iter().map(|(c, _)| c.to_spec(&text, 0, 0)).collect(),
        };
        let mut p = idx.prepare(update, &text).unwrap();
        for i in idx.chunks_needing_vectors(&p).unwrap() {
            idx.attach_vector(&mut p, i, &cache.map[&cs[i].1]).unwrap();
        }
        idx.writer().index_file(&p).unwrap();
    }
    eprintln!("indexed in {:.1} s", t1.elapsed().as_secs_f64());
    drop(idx);

    // Questions.
    let sq = queries(&root, &set);
    let mut all: Vec<String> = sq.iter().map(|q| q.1.clone()).collect();
    for (_, c, ev) in unanswerable(&root, &sq) {
        all.extend(c);
        all.extend(ev);
    }
    let mut qc = VecCache::open(&work.join("query-vectors.bin"));
    let t2 = Instant::now();
    let mut done = 0;
    for q in &all {
        let text = retrieve::query::parse(q).text;
        let k = key(&text);
        if !qc.map.contains_key(&k) {
            let v = e.embed_query(&text).unwrap();
            qc.put(k, &v);
            done += 1;
        }
    }
    qc.flush();
    eprintln!("{done} questions embedded in {:.1} s ({} total)", t2.elapsed().as_secs_f64(), all.len());
}

// ---------------------------------------------------------------- eval

/// Serves cached question vectors under the real model's identity.
struct CachedEmbedder {
    identity: String,
    map: HashMap<u64, Vec<f32>>,
}

impl QueryEmbedder for CachedEmbedder {
    fn identity(&self) -> String {
        self.identity.clone()
    }
    fn dims(&self) -> usize {
        DIM
    }
    fn embed_query(&self, text: &str) -> std::result::Result<Vec<f32>, String> {
        self.map.get(&key(text)).cloned().ok_or_else(|| format!("question not cached: {text}"))
    }
    fn embed_passages(&self, _: &[&str]) -> std::result::Result<Vec<Vec<f32>>, String> {
        Err("not available in the bench".into())
    }
}

/// Ranked documents from a fused candidate list (first occurrence).
fn docs_of(cands: &[Candidate], doc_of: &HashMap<i64, String>) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for c in cands {
        if let Some(d) = doc_of.get(&c.text_id) {
            if seen.insert(d.clone()) {
                out.push(d.clone());
            }
        }
    }
    out
}

fn ndcg10(ranked: &[String], rel: &HashMap<String, f64>) -> f64 {
    let dcg: f64 = ranked
        .iter()
        .take(10)
        .enumerate()
        .map(|(i, d)| rel.get(d).map_or(0.0, |g| (2f64.powf(*g) - 1.0) / ((i + 2) as f64).log2()))
        .sum();
    let mut ideal: Vec<f64> = rel.values().copied().collect();
    ideal.sort_by(|a, b| b.total_cmp(a));
    let idcg: f64 =
        ideal.iter().take(10).enumerate().map(|(i, g)| (2f64.powf(*g) - 1.0) / ((i + 2) as f64).log2()).sum();
    if idcg > 0.0 {
        dcg / idcg
    } else {
        0.0
    }
}

fn recall(ranked: &[String], rel: &HashMap<String, f64>, k: usize) -> f64 {
    let hit = ranked.iter().take(k).filter(|d| rel.contains_key(*d)).count();
    hit as f64 / rel.len().max(1) as f64
}

#[derive(Default, Clone, Copy)]
struct Metric {
    ndcg: f64,
    r10: f64,
    r50: f64,
    n: usize,
}

impl Metric {
    fn add(&mut self, ranked: &[String], rel: &HashMap<String, f64>) {
        self.ndcg += ndcg10(ranked, rel);
        self.r10 += recall(ranked, rel, 10);
        self.r50 += recall(ranked, rel, 50);
        self.n += 1;
    }
    fn json(&self) -> Value {
        let n = self.n.max(1) as f64;
        json!({"ndcg@10": round4(self.ndcg / n), "recall@10": round4(self.r10 / n), "recall@50": round4(self.r50 / n), "n": self.n})
    }
}

fn round4(x: f64) -> f64 {
    (x * 1e4).round() / 1e4
}

fn pct(v: &mut [f64], p: f64) -> f64 {
    v.sort_by(|a, b| a.total_cmp(b));
    if v.is_empty() {
        return f64::NAN;
    }
    v[((v.len() - 1) as f64 * p).round() as usize]
}

fn eval(args: &[String]) {
    let root = PathBuf::from(req(args, "--beir-root"));
    let set = req(args, "--set");
    let work = PathBuf::from(req(args, "--work"));
    let out_path = arg(args, "--out").map_or(work.join("report.json"), PathBuf::from);
    // The model is loaded only for its identity and the index options.
    let e = load_embedder(args);
    let identity = e.identity().to_string();
    let idx = Index::open(
        work.join("index.db"),
        Arc::new(SharedTokenizer::default()),
        index_options(&e, args.iter().any(|a| a == "--hot")),
    )
    .unwrap();
    drop(e);

    // text_id -> document, and text_id -> float vector (from the build's cache).
    let cache = VecCache::open(&work.join("doc-vectors.bin")).map;
    let mut key_of: HashMap<(String, i64), u64> = HashMap::new();
    for l in BufReader::new(File::open(work.join("chunks.tsv")).unwrap()).lines() {
        let l = l.unwrap();
        let f: Vec<&str> = l.split('\t').collect();
        key_of.insert((f[0].to_string(), f[1].parse().unwrap()), f[2].parse().unwrap());
    }
    let mut doc_of: HashMap<i64, String> = HashMap::new();
    let mut chunk_of: HashMap<i64, i64> = HashMap::new();
    let mut float: Vec<(i64, Vec<f32>)> = Vec::new();
    {
        let r = idx.reader().unwrap();
        let mut st = r
            .prepare("SELECT c.chunk_id, c.text_id, c.ordinal, f.rel_path FROM chunks c JOIN files f ON f.file_id = c.file_id ORDER BY c.chunk_id")
            .unwrap();
        let rows: Vec<(i64, i64, i64, String)> = st
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .unwrap()
            .map(|x| x.unwrap())
            .collect();
        for (chunk, text, ord, rel) in rows {
            let doc = rel.trim_end_matches(".txt").to_string();
            if doc_of.contains_key(&text) {
                continue; // a duplicate text: first chunk wins, as in the index
            }
            doc_of.insert(text, doc);
            chunk_of.insert(text, chunk);
            float.push((text, cache[&key_of[&(rel, ord)]].clone()));
        }
    }
    eprintln!("{} distinct texts", float.len());

    let qcache = VecCache::open(&work.join("query-vectors.bin")).map;
    let emb: Arc<dyn QueryEmbedder> = Arc::new(CachedEmbedder { identity: identity.clone(), map: qcache });
    let base = Config { dense_passages: false, ..Config::default() };
    let sq = queries(&root, &set);
    let qtext: HashMap<String, String> = sq.iter().cloned().collect();
    let train = qrels(&root, &set, "train");
    let test = qrels(&root, &set, "test");
    let depths = base.depths;
    let far = || Instant::now() + Duration::from_secs(60);

    // Lanes per question, computed once.
    struct Lanes {
        kw: Vec<LaneHit>,
        bits: Vec<LaneHit>,
        float: Vec<LaneHit>,
        exact: BTreeMap<i64, (i64, ExactKind)>,
    }
    let plain = Retriever::new(idx.clone(), Some(emb.clone()), base.clone());
    let lanes_for = |q: &str| -> Lanes {
        let text = retrieve::query::parse(q).text;
        let r = idx.reader().unwrap();
        let kw: Vec<LaneHit> =
            r.keyword_search(&text, 0, depths.keyword).unwrap().into_iter().map(LaneHit::from).collect();
        let qv = emb.embed_query(&text).unwrap();
        let bits: Vec<LaneHit> =
            r.vector_search(&qv, 0, depths.dense, 0).unwrap().into_iter().map(LaneHit::from).collect();
        let mut fl: Vec<(f32, i64)> =
            float.iter().map(|(t, v)| (v.iter().zip(&qv).map(|(a, b)| a * b).sum::<f32>(), *t)).collect();
        fl.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
        let float: Vec<LaneHit> = fl
            .into_iter()
            .take(depths.dense)
            .map(|(s, t)| LaneHit { text_id: t, chunk_id: chunk_of[&t], score: s as f64 })
            .collect();
        drop(r);
        let ranked = plain.rank(q, 0, QueryType::Auto, far(), true);
        let exact = ranked
            .candidates
            .iter()
            .filter_map(|s| s.candidate.exact.map(|k| (s.candidate.text_id, (s.candidate.chunk_id, k))))
            .collect();
        Lanes { kw, bits, float, exact }
    };
    let t = Instant::now();
    let mut lanes: HashMap<String, Lanes> = HashMap::new();
    for qid in train.keys().chain(test.keys()) {
        lanes.insert(qid.clone(), lanes_for(&qtext[qid]));
    }
    eprintln!("lanes for {} questions in {:.1} s", lanes.len(), t.elapsed().as_secs_f64());
    let with_ids = test.keys().filter(|q| !lanes[*q].exact.is_empty()).count();
    let with_ids_train = train.keys().filter(|q| !lanes[*q].exact.is_empty()).count();

    // Fusion choice on train, all variants reported on both splits.
    let mut methods: Vec<(String, Fusion)> = vec![("rrf60".into(), Fusion::Rrf { k: 60.0 })];
    for w in [0.2, 0.3, 0.4, 0.5, 0.6, 0.7] {
        methods.push((format!("weighted{w}"), Fusion::Weighted { keyword: w }));
    }
    let none = BTreeMap::new();
    let score = |split: &BTreeMap<String, HashMap<String, f64>>, f: &dyn Fn(&Lanes) -> Vec<Candidate>| {
        let mut m = Metric::default();
        for (qid, rel) in split {
            m.add(&docs_of(&f(&lanes[qid]), &doc_of), rel);
        }
        m
    };
    let mut table = serde_json::Map::new();
    let splits = [("train", &train), ("test", &test)];
    let mut row = |name: &str, f: &dyn Fn(&Lanes) -> Vec<Candidate>| {
        let mut o = serde_json::Map::new();
        for (sn, sp) in splits {
            o.insert(sn.into(), score(sp, f).json());
        }
        eprintln!("{name:32} {}", Value::Object(o.clone()));
        table.insert(name.into(), Value::Object(o));
    };
    let rrf = Fusion::Rrf { k: 60.0 };
    let off = ExactPolicy::Off;
    row("keyword_only", &|l| fuse(&l.kw, &[], &none, rrf, true, false, off));
    row("bits_only", &|l| fuse(&[], &l.bits, &none, rrf, false, true, off));
    row("float32_only", &|l| fuse(&[], &l.float, &none, rrf, false, true, off));
    for (name, m) in &methods {
        let m = *m;
        row(&format!("fused_bits_{name}"), &|l| fuse(&l.kw, &l.bits, &none, m, true, true, off));
        row(&format!("fused_float32_{name}"), &|l| fuse(&l.kw, &l.float, &none, m, true, true, off));
        row(&format!("fused_bits_{name}_exact_tier"), &|l| {
            fuse(&l.kw, &l.bits, &l.exact, m, true, true, ExactPolicy::Tier)
        });
        row(&format!("fused_bits_{name}_exact_lift"), &|l| {
            fuse(&l.kw, &l.bits, &l.exact, m, true, true, ExactPolicy::Lift)
        });
        row(&format!("fused_float32_{name}_exact_lift"), &|l| {
            fuse(&l.kw, &l.float, &l.exact, m, true, true, ExactPolicy::Lift)
        });
    }
    let best = methods
        .iter()
        .max_by(|a, b| {
            let g = |n: &str| table[&format!("fused_bits_{n}")]["train"]["ndcg@10"].as_f64().unwrap();
            g(&a.0).total_cmp(&g(&b.0))
        })
        .unwrap()
        .clone();
    eprintln!("best fusion on train: {}", best.0);

    // Sanity: the retriever's own ranking equals the bench's fused bits with
    // the default fusion and the exact tier.
    let mut mismatched = 0;
    for qid in test.keys().take(50) {
        let a = plain.rank(&qtext[qid], 0, QueryType::Auto, far(), true);
        let l = &lanes[qid];
        let b = fuse(&l.kw, &l.bits, &l.exact, base.fusion, true, true, base.exact);
        let ai: Vec<i64> = a.candidates.iter().map(|s| s.candidate.text_id).collect();
        let bi: Vec<i64> = b.iter().map(|c| c.text_id).collect();
        if ai != bi {
            mismatched += 1;
        }
    }

    // ---------------- floor
    let uns = unanswerable(&root, &sq);
    let ranker = Retriever::new(idx.clone(), Some(emb.clone()), base.clone());
    struct QF {
        feats: Vec<(Features, bool, bool)>, // (features, relevant, exact)
    }
    let qfeat = |q: &str, rel: Option<&HashMap<String, f64>>| -> QF {
        let r = ranker.rank(q, 0, QueryType::Auto, far(), true);
        let feats = r
            .candidates
            .iter()
            .take(30)
            .map(|s| {
                let d = doc_of.get(&s.candidate.text_id);
                let relevant = matches!((rel, d), (Some(rel), Some(d)) if rel.contains_key(d));
                (s.features, relevant, s.candidate.exact.is_some())
            })
            .collect();
        QF { feats }
    };
    let t = Instant::now();
    let train_f: Vec<QF> = train.iter().map(|(q, rel)| qfeat(&qtext[q], Some(rel))).collect();
    let test_f: Vec<QF> = test.iter().map(|(q, rel)| qfeat(&qtext[q], Some(rel))).collect();
    let uns_f: Vec<(String, Vec<QF>, Vec<QF>)> = uns
        .iter()
        .map(|(n, c, ev)| {
            (n.clone(), c.iter().map(|q| qfeat(q, None)).collect(), ev.iter().map(|q| qfeat(q, None)).collect())
        })
        .collect();
    eprintln!("floor features in {:.1} s", t.elapsed().as_secs_f64());

    let mut xs = Vec::new();
    let mut ys = Vec::new();
    for q in train_f.iter().chain(uns_f.iter().flat_map(|u| u.1.iter())) {
        for (f, rel, _) in &q.feats {
            xs.push(f.to_array());
            ys.push(*rel);
        }
    }
    let full = fit_logistic(&xs, &ys, FULL_MASK, 3000, 1e-3);
    let kwo = fit_logistic(&xs, &ys, KEYWORD_ONLY_MASK, 3000, 1e-3);
    // Question confidence with the exact rule, given a floor.
    let conf = |q: &QF, w: &Weights, floor: Option<f32>| -> f32 {
        q.feats
            .iter()
            .map(|(f, _, ex)| {
                let p = w.probability(f);
                match (ex, floor) {
                    (true, Some(fl)) => p.max(fl),
                    _ => p,
                }
            })
            .fold(0.0, f32::max)
    };
    let mut floor_report = serde_json::Map::new();
    let mut chosen = BTreeMap::new();
    for (mname, w) in [("full", &full), ("keyword_only", &kwo)] {
        // Floor chosen on train answerable vs calibration unanswerable
        // (the exact rule is ignored while choosing: it needs the floor).
        let a: Vec<f32> = train_f.iter().map(|q| conf(q, w, None)).collect();
        let u: Vec<f32> = uns_f.iter().flat_map(|x| x.1.iter()).map(|q| conf(q, w, None)).collect();
        let fl = choose_floor(&a, &u);
        chosen.insert(mname, fl);
        let at: Vec<f32> = test_f.iter().map(|q| conf(q, w, Some(fl))).collect();
        let mut o = serde_json::Map::new();
        o.insert("floor".into(), json!(fl));
        o.insert("weights".into(), json!({"bias": w.bias, "w": w.w}));
        let (pt, rt) = refusal_pr(&a, &u, fl);
        o.insert("train_calibration".into(), json!({"refusal_precision": round4(pt), "refusal_recall": round4(rt)}));
        // Answerable test questions wrongly refused, and how many of those
        // had a relevant document in the fused top 10.
        let refused: Vec<usize> = (0..test_f.len()).filter(|&i| at[i] < fl).collect();
        let lost = refused.iter().filter(|&&i| test_f[i].feats.iter().take(10).any(|x| x.1)).count();
        o.insert(
            "test_answerable_refused".into(),
            json!({"refused": refused.len(), "of": test_f.len(), "with_relevant_in_top10": lost}),
        );
        let mut all_u = Vec::new();
        for (n, _, ev) in &uns_f {
            let ue: Vec<f32> = ev.iter().map(|q| conf(q, w, Some(fl))).collect();
            let (p, r) = refusal_pr(&at, &ue, fl);
            o.insert(
                format!("test_vs_{n}"),
                json!({"refusal_precision": round4(p), "refusal_recall": round4(r), "n_unanswerable": ue.len()}),
            );
            if n == "fiqa" || n == "pseudo_words" {
                all_u.extend(ue);
            }
        }
        let (p, r) = refusal_pr(&at, &all_u, fl);
        o.insert(
            "test_vs_fiqa_and_pseudo".into(),
            json!({"refusal_precision": round4(p), "refusal_recall": round4(r), "n_unanswerable": all_u.len()}),
        );
        eprintln!("floor {mname}: {}", Value::Object(o.clone()));
        floor_report.insert(mname.into(), Value::Object(o));
    }

    // ---------------- latency of the contract calls, with the fitted floor
    let fitted = Calibration {
        model: Some(identity.clone()),
        tokenizer: format!("swarm-tokenizer/{}", swarm_tokenizer::TOKENIZER_VERSION),
        full,
        keyword_only: kwo,
        floor: chosen["full"],
        floor_keyword_only: chosen["keyword_only"],
        dense_match: base.calibration.dense_match,
        topic_full: base.calibration.topic_full,
        topic_keyword_only: base.calibration.topic_keyword_only,
        provenance: "bench".into(),
    };
    let r = Retriever::new(idx.clone(), Some(emb.clone()), Config { calibration: fitted, ..base.clone() });
    let (mut lr, mut lp) = (Vec::new(), Vec::new());
    for qid in test.keys().take(200) {
        let t = Instant::now();
        let _ = r.retrieve(&Request::new(qtext[qid].clone(), 0)).unwrap();
        lr.push(t.elapsed().as_secs_f64() * 1e3);
        let t = Instant::now();
        let _ = r.probe(&ProbeRequest::new(qtext[qid].clone(), 0)).unwrap();
        lp.push(t.elapsed().as_secs_f64() * 1e3);
    }

    let report = json!({
        "model": identity,
        "distinct_texts": float.len(),
        "documents": doc_of.values().collect::<HashSet<_>>().len(),
        "depths": {"keyword": depths.keyword, "dense": depths.dense, "exact": depths.exact},
        "questions_with_exact_matches": {"train": with_ids_train, "test": with_ids},
        "retriever_vs_bench_fusion_mismatches_of_50": mismatched,
        "retrieval": Value::Object(table),
        "best_fusion_on_train": best.0,
        "floor": Value::Object(floor_report),
        "latency_ms_cached_query_vectors": {
            "retrieve_keyword_passages": {"p50": pct(&mut lr.clone(), 0.5), "p95": pct(&mut lr, 0.95)},
            "probe": {"p50": pct(&mut lp.clone(), 0.5), "p95": pct(&mut lp, 0.95)},
        },
    });
    fs::write(&out_path, serde_json::to_string_pretty(&report).unwrap()).unwrap();
    eprintln!("wrote {}", out_path.display());
}

// ---------------------------------------------------------------- dump

fn valid_term(t: &str) -> bool {
    !t.is_empty() && t.len() <= 64 && !t.bytes().any(|b| b.is_ascii_whitespace() || b == 0)
}

/// BM25 over every distinct text in memory, with the store's idf, k1, b and lengths, and a
/// choice of term count.
struct MemBm25 {
    postings: HashMap<String, Vec<(i64, u32)>>,
    len: HashMap<i64, u32>,
    avgdl: f64,
    n: f64,
}

#[derive(Clone, Copy)]
enum Tf {
    One,
    Exact,
    Bucket(u32),
}

impl MemBm25 {
    fn new(texts: &[(i64, String)], tok: &dyn index::tokenize::Tokenizer) -> MemBm25 {
        let mut postings: HashMap<String, Vec<(i64, u32)>> = HashMap::new();
        let mut len = HashMap::new();
        let mut total = 0u64;
        for (id, text) in texts {
            let mut tf: HashMap<String, u32> = HashMap::new();
            let mut l = 0u32;
            tok.tokenize(text, &mut |t| {
                if valid_term(t) {
                    l += 1;
                    *tf.entry(t.to_owned()).or_default() += 1;
                }
            });
            total += u64::from(l);
            len.insert(*id, l);
            for (t, c) in tf {
                postings.entry(t).or_default().push((*id, c));
            }
        }
        let n = texts.len() as f64;
        MemBm25 { postings, len, avgdl: (total as f64 / n.max(1.0)).max(1.0), n }
    }

    fn search(&self, terms: &[String], tf: Tf, limit: usize, chunk_of: &HashMap<i64, i64>) -> Vec<LaneHit> {
        const K1: f64 = 1.2;
        const B: f64 = 0.75;
        let mut terms: Vec<&String> = terms.iter().collect();
        terms.sort();
        terms.dedup();
        let mut score: HashMap<i64, f64> = HashMap::new();
        for t in terms {
            let Some(p) = self.postings.get(t) else { continue };
            let df = p.len() as f64;
            let idf = (1.0 + (self.n - df + 0.5) / (df + 0.5)).ln();
            for &(id, c) in p {
                let f = match tf {
                    Tf::One => 1.0,
                    Tf::Exact => f64::from(c),
                    Tf::Bucket(cap) => f64::from((1u32 << (31 - c.leading_zeros())).min(cap)),
                };
                let norm = 1.0 - B + B * f64::from(self.len[&id]) / self.avgdl;
                *score.entry(id).or_default() += idf * f * (K1 + 1.0) / (f + K1 * norm);
            }
        }
        let mut v: Vec<(f64, i64)> = score.into_iter().map(|(id, s)| (s, id)).collect();
        v.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
        v.into_iter().take(limit).map(|(s, t)| LaneHit { text_id: t, chunk_id: chunk_of[&t], score: s }).collect()
    }
}

fn dump(args: &[String]) {
    let root = PathBuf::from(req(args, "--beir-root"));
    let set = req(args, "--set");
    let work = PathBuf::from(req(args, "--work"));
    let split = arg(args, "--split").unwrap_or_else(|| "test".into());
    let depth: usize = arg(args, "--depth").map_or(50, |s| s.parse().unwrap());
    let max_q: usize = arg(args, "--max-questions").map_or(usize::MAX, |s| s.parse().unwrap());
    let out_path = arg(args, "--out").map_or(work.join("dump.jsonl"), PathBuf::from);
    let e = load_embedder(args);
    let identity = e.identity().to_string();
    let idx = Index::open(
        work.join("index.db"),
        Arc::new(SharedTokenizer::default()),
        index_options(&e, args.iter().any(|a| a == "--hot")),
    )
    .unwrap();
    drop(e);

    // Every distinct text: its document, first chunk, float vector and text (read from its file).
    let cache = VecCache::open(&work.join("doc-vectors.bin")).map;
    let mut key_of: HashMap<(String, i64), u64> = HashMap::new();
    for l in BufReader::new(File::open(work.join("chunks.tsv")).unwrap()).lines() {
        let l = l.unwrap();
        let f: Vec<&str> = l.split('\t').collect();
        key_of.insert((f[0].to_string(), f[1].parse().unwrap()), f[2].parse().unwrap());
    }
    let mut doc_of: HashMap<i64, String> = HashMap::new();
    let mut chunk_of: HashMap<i64, i64> = HashMap::new();
    let mut float: Vec<(i64, Vec<f32>)> = Vec::new();
    let mut texts: Vec<(i64, String)> = Vec::new();
    {
        let r = idx.reader().unwrap();
        let mut st = r
            .prepare("SELECT c.chunk_id, c.text_id, c.ordinal, f.rel_path FROM chunks c JOIN files f ON f.file_id = c.file_id ORDER BY c.chunk_id")
            .unwrap();
        let rows: Vec<(i64, i64, i64, String)> = st
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .unwrap()
            .map(|x| x.unwrap())
            .collect();
        let mut file_text: HashMap<String, String> = HashMap::new();
        for (chunk, text, ord, rel) in rows {
            if doc_of.contains_key(&text) {
                continue;
            }
            let loc = r.chunk_location(chunk, 0).unwrap().unwrap();
            let body = file_text
                .entry(rel.clone())
                .or_insert_with(|| fs::read_to_string(work.join("files").join(&rel)).unwrap());
            texts.push((text, body[loc.start..loc.end].to_string()));
            doc_of.insert(text, rel.trim_end_matches(".txt").to_string());
            chunk_of.insert(text, chunk);
            float.push((text, cache[&key_of[&(rel, ord)]].clone()));
        }
    }
    eprintln!("{} distinct texts", float.len());

    // 4-bit codes: per dimension, 16 levels over the corpus's range; scored against the float question.
    let mut lo = vec![f32::INFINITY; DIM];
    let mut hi = vec![f32::NEG_INFINITY; DIM];
    for (_, v) in &float {
        for d in 0..DIM {
            lo[d] = lo[d].min(v[d]);
            hi[d] = hi[d].max(v[d]);
        }
    }
    let q4: Vec<(i64, Vec<f32>)> = float
        .iter()
        .map(|(t, v)| {
            let deq = (0..DIM)
                .map(|d| {
                    let step = (hi[d] - lo[d]).max(1e-12) / 15.0;
                    lo[d] + ((v[d] - lo[d]) / step).round().clamp(0.0, 15.0) * step
                })
                .collect();
            (*t, deq)
        })
        .collect();
    let mem = MemBm25::new(&texts, idx.tokenizer().as_ref());

    let qcache = VecCache::open(&work.join("query-vectors.bin")).map;
    let emb: Arc<dyn QueryEmbedder> = Arc::new(CachedEmbedder { identity, map: qcache });
    let base = Config { dense_passages: false, ..Config::default() };
    let depths = base.depths;
    let plain = Retriever::new(idx.clone(), Some(emb.clone()), base.clone());
    let qtext: HashMap<String, String> = queries(&root, &set).into_iter().collect();
    let rel = qrels(&root, &set, &split);
    let far = || Instant::now() + Duration::from_secs(60);
    let exact_scan = |vecs: &[(i64, Vec<f32>)], qv: &[f32]| -> Vec<LaneHit> {
        let mut s: Vec<(f32, i64)> =
            vecs.iter().map(|(t, v)| (v.iter().zip(qv).map(|(a, b)| a * b).sum::<f32>(), *t)).collect();
        s.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
        s.into_iter()
            .take(depths.dense)
            .map(|(sc, t)| LaneHit { text_id: t, chunk_id: chunk_of[&t], score: f64::from(sc) })
            .collect()
    };

    let mut out = BufWriter::new(File::create(&out_path).unwrap());
    let mut listed: HashSet<i64> = HashSet::new();
    let (mut same_tf1, mut checked) = (0usize, 0usize);
    let t0 = Instant::now();
    for (n, (qid, rels)) in rel.iter().enumerate() {
        if n >= max_q {
            break;
        }
        let q = &qtext[qid];
        let text = retrieve::query::parse(q).text;
        let r = idx.reader().unwrap();
        let store_kw: Vec<LaneHit> =
            r.keyword_search(&text, 0, depths.keyword).unwrap().into_iter().map(LaneHit::from).collect();
        let terms: Vec<String> = r.query_terms(&text).into_iter().filter(|t| !t.prefix).map(|t| t.term).collect();
        let qv = emb.embed_query(&text).unwrap();
        let bits: Vec<LaneHit> =
            r.vector_search(&qv, 0, depths.dense, 0).unwrap().into_iter().map(LaneHit::from).collect();
        drop(r);
        let mem_tf1 = mem.search(&terms, Tf::One, depths.keyword, &chunk_of);
        checked += 1;
        let a: Vec<i64> = store_kw.iter().take(10).map(|h| h.text_id).collect();
        let b: Vec<i64> = mem_tf1.iter().take(10).map(|h| h.text_id).collect();
        if a == b {
            same_tf1 += 1;
        }
        let kws = [
            ("tf1", store_kw),
            ("exact", mem.search(&terms, Tf::Exact, depths.keyword, &chunk_of)),
            ("bucket4", mem.search(&terms, Tf::Bucket(4), depths.keyword, &chunk_of)),
        ];
        let denses = [("bits", bits), ("q4", exact_scan(&q4, &qv)), ("f32", exact_scan(&float, &qv))];
        let ranked = plain.rank(q, 0, QueryType::Auto, far(), true);
        let exact: BTreeMap<i64, (i64, ExactKind)> = ranked
            .candidates
            .iter()
            .filter_map(|s| s.candidate.exact.map(|k| (s.candidate.text_id, (s.candidate.chunk_id, k))))
            .collect();
        let mut configs = serde_json::Map::new();
        for (kn, kw) in &kws {
            for (dn, dense) in &denses {
                let fused = fuse(kw, dense, &exact, base.fusion, true, true, base.exact);
                let ids: Vec<i64> = fused.iter().take(depth).map(|c| c.text_id).collect();
                listed.extend(ids.iter().copied());
                configs.insert(format!("{kn}+{dn}"), json!(ids));
            }
        }
        let line = json!({"set": set, "qid": qid, "question": q, "rel": rels, "configs": configs});
        writeln!(out, "{line}").unwrap();
        if (n + 1) % 100 == 0 {
            eprintln!("{} questions in {:.0} s", n + 1, t0.elapsed().as_secs_f64());
        }
    }
    out.flush().unwrap();
    let mut tw = BufWriter::new(File::create(work.join("dump-texts.jsonl")).unwrap());
    for (id, t) in &texts {
        if listed.contains(id) {
            writeln!(tw, "{}", json!({"text_id": id, "doc": doc_of[id], "text": t})).unwrap();
        }
    }
    tw.flush().unwrap();
    let meta = json!({"set": set, "split": split, "questions": checked, "texts": texts.len(), "listed_texts": listed.len(),
        "depth": depth, "tf1_memory_matches_store_top10": same_tf1, "fusion": format!("{:?}", base.fusion),
        "exact_policy": format!("{:?}", base.exact)});
    fs::write(work.join("dump-meta.json"), format!("{meta}\n")).unwrap();
    eprintln!("{meta}");
}

/// The hot-tier gain: dense lane and fused lanes before and after the queried files are promoted.
fn hot(args: &[String]) {
    let root = PathBuf::from(req(args, "--beir-root"));
    let set = req(args, "--set");
    let work = PathBuf::from(req(args, "--work"));
    let e = load_embedder(args);
    let identity = e.identity().to_string();
    let idx =
        Index::open(work.join("index.db"), Arc::new(SharedTokenizer::default()), index_options(&e, true)).unwrap();
    drop(e);
    let cache = VecCache::open(&work.join("doc-vectors.bin")).map;
    let mut key_of: HashMap<(String, i64), u64> = HashMap::new();
    for l in BufReader::new(File::open(work.join("chunks.tsv")).unwrap()).lines() {
        let l = l.unwrap();
        let f: Vec<&str> = l.split('\t').collect();
        key_of.insert((f[0].to_string(), f[1].parse().unwrap()), f[2].parse().unwrap());
    }
    let mut doc_of: HashMap<i64, String> = HashMap::new();
    let mut vec_of: HashMap<i64, Vec<f32>> = HashMap::new();
    let mut file_of_text: HashMap<i64, index::FileId> = HashMap::new();
    {
        let r = idx.reader().unwrap();
        let mut st = r
            .prepare("SELECT c.text_id, c.ordinal, f.rel_path, f.file_id FROM chunks c JOIN files f ON f.file_id = c.file_id ORDER BY c.chunk_id")
            .unwrap();
        let rows: Vec<(i64, i64, String, index::FileId)> = st
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .unwrap()
            .map(|x| x.unwrap())
            .collect();
        for (text, ord, rel, file) in rows {
            if doc_of.contains_key(&text) {
                continue;
            }
            doc_of.insert(text, rel.trim_end_matches(".txt").to_string());
            vec_of.insert(text, cache[&key_of[&(rel, ord)]].clone());
            file_of_text.insert(text, file);
        }
    }
    let qcache = VecCache::open(&work.join("query-vectors.bin")).map;
    let emb: Arc<dyn QueryEmbedder> = Arc::new(CachedEmbedder { identity, map: qcache });
    let base = Config { dense_passages: false, ..Config::default() };
    let sq = queries(&root, &set);
    let qtext: HashMap<String, String> = sq.into_iter().collect();
    let test = qrels(&root, &set, "test");
    let depths = base.depths;
    let rrf = Fusion::Rrf { k: 60.0 };
    let none = BTreeMap::new();
    let rescore = std::cell::Cell::new(0usize);
    let lanes = |qid: &str| -> (Vec<LaneHit>, Vec<LaneHit>) {
        let text = retrieve::query::parse(&qtext[qid]).text;
        let r = idx.reader().unwrap();
        let kw: Vec<LaneHit> =
            r.keyword_search(&text, 0, depths.keyword).unwrap().into_iter().map(LaneHit::from).collect();
        let qv = emb.embed_query(&text).unwrap();
        let bits: Vec<LaneHit> =
            r.vector_search(&qv, 0, depths.dense, rescore.get()).unwrap().into_iter().map(LaneHit::from).collect();
        (kw, bits)
    };
    let score = |kind: &str| -> (Metric, Vec<Vec<String>>) {
        let mut m = Metric::default();
        let mut tops = Vec::new();
        for (qid, rel) in &test {
            let (kw, bits) = lanes(qid);
            let c = match kind {
                "dense" => fuse(&[], &bits, &none, rrf, false, true, ExactPolicy::Off),
                _ => fuse(&kw, &bits, &none, rrf, true, true, ExactPolicy::Off),
            };
            let docs = docs_of(&c, &doc_of);
            m.add(&docs, rel);
            tops.push(docs);
        }
        (m, tops)
    };
    let (d_off, tops) = score("dense");
    let (f_off, _) = score("fused");
    // The node promotes the files of the results a query returned: the top 10 documents.
    let mut files: HashSet<index::FileId> = HashSet::new();
    let doc_text: HashMap<&String, i64> = doc_of.iter().map(|(t, d)| (d, *t)).collect();
    for t in &tops {
        for d in t.iter().take(10) {
            files.insert(file_of_text[&doc_text[d]]);
        }
    }
    let by_file = |f: index::FileId| -> Vec<(i64, Vec<f32>)> {
        file_of_text.iter().filter(|(_, ff)| **ff == f).map(|(t, _)| (*t, vec_of[t].clone())).collect()
    };
    let t0 = Instant::now();
    let queried = idx.writer().hot_note_queried(&files.iter().copied().collect::<Vec<_>>(), 1).unwrap();
    for f in &queried {
        idx.writer().hot_promote(*f, &by_file(*f), 1).unwrap();
    }
    let promote_s = t0.elapsed().as_secs_f64();
    rescore.set(depths.dense * 2);
    let (d_on, _) = score("dense");
    let (f_on, _) = score("fused");
    let float = {
        let mut m = Metric::default();
        for (qid, rel) in &test {
            let qv = emb.embed_query(&retrieve::query::parse(&qtext[qid]).text).unwrap();
            let mut fl: Vec<(f32, i64)> =
                vec_of.iter().map(|(t, v)| (v.iter().zip(&qv).map(|(a, b)| a * b).sum::<f32>(), *t)).collect();
            fl.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
            let c: Vec<LaneHit> = fl
                .into_iter()
                .take(depths.dense)
                .map(|(s, t)| LaneHit { text_id: t, chunk_id: 0, score: s as f64 })
                .collect();
            m.add(&docs_of(&fuse(&[], &c, &none, rrf, false, true, ExactPolicy::Off), &doc_of), rel);
        }
        m
    };
    let out = json!({
        "set": set, "test_questions": test.len(), "texts": doc_of.len(),
        "files_total": files.len().max(1) , "files_promoted": queried.len(),
        "dense_off": d_off.json(), "dense_on": d_on.json(), "dense_float32": float.json(),
        "fused_off": f_off.json(), "fused_on": f_on.json(), "promote_seconds": promote_s,
    });
    println!("{out}");
    fs::write(arg(args, "--out").map_or(work.join("hot.json"), PathBuf::from), format!("{out}\n")).unwrap();
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        Some("build") => build(&args),
        Some("eval") => eval(&args),
        Some("dump") => dump(&args),
        Some("hot") => hot(&args),
        _ => {
            eprintln!("usage: retrieve-bench build|eval|dump ... (see the file header)");
            std::process::exit(2);
        }
    }
}
