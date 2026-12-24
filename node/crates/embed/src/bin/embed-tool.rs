//! Build-time and measurement tool for the embed crate. Not shipped.
//!
//! ```text
//! embed-tool make-projection --seed N --in-dims D --out-dims K --file PATH
//! embed-tool write-manifest --model-dir DIR --id ID --revision REV --dims D
//!            --max-tokens N --pooling cls|mean --normalize true|false
//!            [--query-prefix S] [--document-prefix S] [--reducer FILE]...
//!            [--provenance KEY=VALUE]...
//! embed-tool identity --model-dir DIR [--variant fp32|int8]
//! embed-tool embed --model-dir DIR --variant V --threads N --input TEXTS.jsonl --output VECS.f32
//! embed-tool tokens --model-dir DIR --input TEXTS.jsonl --output IDS.jsonl
//! embed-tool bench --model-dir DIR --variant V --threads N --input TEXTS.jsonl
//!            [--repeat R] [--batch-size B] [--spin]
//! embed-tool beir --model-dir DIR --variant V --threads N --data BEIR_DIR [--reduce-dims 128]
//! ```
//!
//! Input `.jsonl` files hold one JSON string, or one object with a `text`
//! field, per line.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, missing_docs)]

use embed::*;
use std::collections::{BTreeMap, HashMap};
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

type R<T> = std::result::Result<T, Box<dyn std::error::Error>>;

struct Args {
    flags: HashMap<String, Vec<String>>,
}

impl Args {
    fn parse(rest: &[String]) -> Self {
        let mut flags: HashMap<String, Vec<String>> = HashMap::new();
        let mut i = 0;
        while i < rest.len() {
            let k = rest[i].trim_start_matches("--").to_string();
            if i + 1 < rest.len() && !rest[i + 1].starts_with("--") {
                flags.entry(k).or_default().push(rest[i + 1].clone());
                i += 2;
            } else {
                flags.entry(k).or_default().push("true".into());
                i += 1;
            }
        }
        Args { flags }
    }
    fn get(&self, k: &str) -> Option<&str> {
        self.flags.get(k).and_then(|v| v.last()).map(|s| s.as_str())
    }
    fn req(&self, k: &str) -> R<&str> {
        self.get(k).ok_or_else(|| format!("missing --{k}").into())
    }
    fn all(&self, k: &str) -> Vec<String> {
        self.flags.get(k).cloned().unwrap_or_default()
    }
    fn num<T: std::str::FromStr>(&self, k: &str, default: T) -> R<T>
    where
        T::Err: std::fmt::Display,
    {
        match self.get(k) {
            None => Ok(default),
            Some(s) => s.parse().map_err(|e| format!("--{k}: {e}").into()),
        }
    }
}

fn main() {
    let argv: Vec<String> = std::env::args().collect();
    let Some(cmd) = argv.get(1) else {
        eprintln!("usage: embed-tool <command> ...; see the source header");
        std::process::exit(2);
    };
    let a = Args::parse(&argv[2..]);
    let r = match cmd.as_str() {
        "make-projection" => make_projection(&a),
        "write-manifest" => write_manifest(&a),
        "identity" => identity(&a),
        "embed" => embed_cmd(&a),
        "tokens" => tokens_cmd(&a),
        "bench" => bench(&a),
        "beir" => beir(&a),
        _ => Err(format!("unknown command {cmd}").into()),
    };
    if let Err(e) = r {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}

fn make_projection(a: &Args) -> R<()> {
    let p =
        SeededProjection::generate(a.req("seed")?.parse()?, a.req("in-dims")?.parse()?, a.req("out-dims")?.parse()?)?;
    let file = PathBuf::from(a.req("file")?);
    p.save(&file)?;
    println!("{} sha256 {} id {}", file.display(), p.sha256(), p.id());
    Ok(())
}

fn write_manifest(a: &Args) -> R<()> {
    let dir = PathBuf::from(a.req("model-dir")?);
    let model = ModelDescriptor {
        id: a.req("id")?.into(),
        revision: a.req("revision")?.into(),
        dims: a.req("dims")?.parse()?,
        max_tokens: a.req("max-tokens")?.parse()?,
        query_prefix: a.get("query-prefix").unwrap_or("").into(),
        document_prefix: a.get("document-prefix").unwrap_or("").into(),
        pooling: match a.req("pooling")? {
            "cls" => Pooling::Cls,
            "mean" => Pooling::Mean,
            p => return Err(format!("pooling {p}").into()),
        },
        normalize: a.req("normalize")?.parse()?,
    };
    let mut variants = BTreeMap::new();
    for (v, f) in [(Variant::Fp32, "model.onnx"), (Variant::Int8, "model.int8.onnx")] {
        if dir.join(f).exists() {
            variants.insert(v, file_entry(&dir, f)?);
        }
    }
    let mut reducers = Vec::new();
    for f in a.all("reducer") {
        let p = SeededProjection::load(&dir.join(&f))?;
        if p.input_dims() != model.dims {
            return Err(format!("{f}: input dims {} != {}", p.input_dims(), model.dims).into());
        }
        reducers.push(ReducerEntry { dims: p.output_dims(), file: file_entry(&dir, &f)? });
    }
    let mut provenance = BTreeMap::new();
    for kv in a.all("provenance") {
        let (k, v) = kv.split_once('=').ok_or("--provenance KEY=VALUE")?;
        provenance.insert(k.to_string(), v.to_string());
    }
    let m = Manifest {
        format: MANIFEST_FORMAT,
        model,
        tokenizer: file_entry(&dir, "tokenizer.json")?,
        variants,
        reducers,
        provenance,
    };
    m.write(&dir)?;
    for v in m.variants.keys() {
        println!("{}", m.identity(&dir, *v)?);
    }
    Ok(())
}

fn options(a: &Args) -> R<Options> {
    let mut o = Options::new(a.num("threads", 1)?);
    o.variant = a.get("variant").unwrap_or("int8").parse()?;
    o.batch_size = a.num("batch-size", o.batch_size)?;
    o.spin = a.get("spin").is_some();
    o.max_padding_waste = a.num("max-waste", o.max_padding_waste)?;
    Ok(o)
}

fn identity(a: &Args) -> R<()> {
    let dir = PathBuf::from(a.req("model-dir")?);
    let m = Manifest::read(&dir)?;
    let v: Variant = a.get("variant").unwrap_or("int8").parse()?;
    println!("{}", m.identity(&dir, v)?);
    Ok(())
}

fn read_texts(path: &Path) -> R<Vec<String>> {
    let f = std::io::BufReader::new(std::fs::File::open(path)?);
    let mut out = Vec::new();
    for line in f.lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let v: serde_json::Value = serde_json::from_str(&line)?;
        out.push(match v {
            serde_json::Value::String(s) => s,
            serde_json::Value::Object(o) => {
                o.get("text").and_then(|t| t.as_str()).ok_or("object without text")?.to_string()
            }
            _ => return Err("line is neither a string nor an object".into()),
        });
    }
    Ok(out)
}

fn embed_cmd(a: &Args) -> R<()> {
    let e = Embedder::load(a.req("model-dir")?, options(a)?)?;
    let texts = read_texts(Path::new(a.req("input")?))?;
    let refs: Vec<&str> = texts.iter().map(|s| s.as_str()).collect();
    let query = a.get("query").is_some();
    let vecs = if query {
        refs.iter().map(|t| e.embed_query(t)).collect::<Result<Vec<_>>>()?
    } else {
        e.embed_documents(&refs)?
    };
    let mut w = std::io::BufWriter::new(std::fs::File::create(a.req("output")?)?);
    for v in &vecs {
        for x in v {
            w.write_all(&x.to_le_bytes())?;
        }
    }
    w.flush()?;
    eprintln!("{} vectors of {} dims, {}", vecs.len(), e.dims(), e.identity());
    Ok(())
}

fn tokens_cmd(a: &Args) -> R<()> {
    // Content tokens as counted for chunking, plus spans, for comparison
    // with the Python tokenizer.
    let mut o = Options::new(1);
    o.variant = a.get("variant").unwrap_or("int8").parse()?;
    let e = Embedder::load(a.req("model-dir")?, o)?;
    let texts = read_texts(Path::new(a.req("input")?))?;
    let mut w = std::io::BufWriter::new(std::fs::File::create(a.req("output")?)?);
    for t in &texts {
        let spans = e.token_spans(t)?;
        let spans: Vec<[usize; 2]> = spans.iter().map(|r| [r.start, r.end]).collect();
        writeln!(w, "{}", serde_json::json!({"count": e.count_tokens(t)?, "spans": spans}))?;
    }
    Ok(())
}

/// VmRSS and VmHWM from /proc/self/status, in KiB (Linux only).
fn mem_kib() -> (u64, u64) {
    let s = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let get = |k: &str| {
        s.lines()
            .find(|l| l.starts_with(k))
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|v| v.parse().ok())
            .unwrap_or(0)
    };
    (get("VmRSS:"), get("VmHWM:"))
}

fn bench(a: &Args) -> R<()> {
    let (rss0, _) = mem_kib();
    let t = Instant::now();
    let e = Embedder::load(a.req("model-dir")?, options(a)?)?;
    let load_s = t.elapsed().as_secs_f64();
    let (rss_loaded, hwm_loaded) = mem_kib();
    let texts = read_texts(Path::new(a.req("input")?))?;
    let refs: Vec<&str> = texts.iter().map(|s| s.as_str()).collect();
    let tokens: usize =
        refs.iter().map(|t| e.count_tokens(t).map(|n| n.min(e.descriptor().max_tokens - 2))).sum::<Result<usize>>()?;
    // One small call so the first-run allocations are not counted as idle.
    e.embed_query("warm up")?;
    let (rss_idle, _) = mem_kib();
    println!(
        "identity {}\nthreads {} spin {} batch {}\nload {:.2}s rss before load {} KiB, after load {} KiB (hwm {}), idle after warm-up {} KiB",
        e.identity(),
        e.options().intra_threads,
        e.options().spin,
        e.options().batch_size,
        load_s,
        rss0,
        rss_loaded,
        hwm_loaded,
        rss_idle
    );
    println!("texts {} mean tokens {:.1}", refs.len(), tokens as f64 / refs.len() as f64);
    let repeat: usize = a.num("repeat", 3)?;
    let mut rates = Vec::new();
    for r in 0..repeat {
        let t = Instant::now();
        let (v, stats) = e.embed_documents_with_stats(&refs)?;
        let s = t.elapsed().as_secs_f64();
        assert_eq!(v.len(), refs.len());
        let rate = refs.len() as f64 / s;
        rates.push(rate);
        let (rss, hwm) = mem_kib();
        println!(
            "run {r}: {s:.2}s {rate:.2} chunks/s ({:.0} tokens/s) batches {} padding {:.1}% rss {rss} KiB hwm {hwm} KiB",
            tokens as f64 / s,
            stats.batches,
            stats.padding_ratio() * 100.0
        );
    }
    rates.sort_by(|x, y| x.partial_cmp(y).unwrap());
    println!("chunks/s min {:.2} median {:.2} max {:.2}", rates[0], rates[rates.len() / 2], rates[rates.len() - 1]);
    let (rss, hwm) = mem_kib();
    println!("final rss {rss} KiB, peak (VmHWM) {hwm} KiB");
    Ok(())
}

// ---- BEIR retrieval evaluation -------------------------------------------

fn read_jsonl_objs(path: &Path) -> R<Vec<serde_json::Value>> {
    let f = std::io::BufReader::new(std::fs::File::open(path)?);
    let mut out = Vec::new();
    for line in f.lines() {
        let line = line?;
        if !line.trim().is_empty() {
            out.push(serde_json::from_str(&line)?);
        }
    }
    Ok(out)
}

fn ndcg10(ranked: &[usize], rel: &HashMap<usize, f64>) -> f64 {
    let dcg: f64 = ranked
        .iter()
        .take(10)
        .enumerate()
        .map(|(i, d)| rel.get(d).copied().unwrap_or(0.0) / ((i + 2) as f64).log2())
        .sum();
    let mut ideal: Vec<f64> = rel.values().copied().collect();
    ideal.sort_by(|a, b| b.partial_cmp(a).unwrap());
    let idcg: f64 = ideal.iter().take(10).enumerate().map(|(i, r)| r / ((i + 2) as f64).log2()).sum();
    if idcg == 0.0 {
        0.0
    } else {
        dcg / idcg
    }
}

fn top_k(scores: &[f32], k: usize) -> Vec<usize> {
    let mut idx: Vec<usize> = (0..scores.len()).collect();
    idx.sort_by(|&a, &b| scores[b].partial_cmp(&scores[a]).unwrap().then(a.cmp(&b)));
    idx.truncate(k);
    idx
}

fn dot(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

/// nDCG@10 and recall@100 of several scoring schemes over one BEIR set,
/// all from the same embeddings. Embeddings are cached next to `--cache`.
fn beir(a: &Args) -> R<()> {
    let data = PathBuf::from(a.req("data")?);
    let e = Embedder::load(a.req("model-dir")?, options(a)?)?;
    let corpus = read_jsonl_objs(&data.join("corpus.jsonl"))?;
    let queries = read_jsonl_objs(&data.join("queries.jsonl"))?;
    let mut qrels: HashMap<String, HashMap<String, f64>> = HashMap::new();
    for line in std::fs::read_to_string(data.join("qrels/test.tsv"))?.lines().skip(1) {
        let f: Vec<&str> = line.split('\t').collect();
        if f.len() == 3 {
            qrels.entry(f[0].into()).or_default().insert(f[1].into(), f[2].parse()?);
        }
    }
    let doc_ids: Vec<String> = corpus.iter().map(|d| d["_id"].as_str().unwrap().to_string()).collect();
    let doc_index: HashMap<&str, usize> = doc_ids.iter().enumerate().map(|(i, d)| (d.as_str(), i)).collect();
    // BEIR convention: title + " " + text.
    let doc_texts: Vec<String> = corpus
        .iter()
        .map(|d| {
            let title = d.get("title").and_then(|t| t.as_str()).unwrap_or("");
            let text = d["text"].as_str().unwrap_or("");
            if title.is_empty() {
                text.to_string()
            } else {
                format!("{title} {text}")
            }
        })
        .collect();
    let qs: Vec<(String, String)> = queries
        .iter()
        .filter_map(|q| {
            let id = q["_id"].as_str()?.to_string();
            qrels.contains_key(&id).then(|| (id, q["text"].as_str().unwrap_or("").to_string()))
        })
        .collect();

    let cache = a.get("cache").map(PathBuf::from);
    let load_cached = |p: &Path, n: usize, d: usize| -> Option<Vec<Vec<f32>>> {
        let b = std::fs::read(p).ok()?;
        (b.len() == n * d * 4).then(|| {
            b.chunks_exact(d * 4)
                .map(|r| r.as_chunks::<4>().0.iter().map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect())
                .collect()
        })
    };
    let save = |p: &Path, v: &[Vec<f32>]| {
        let mut b = Vec::with_capacity(v.len() * v[0].len() * 4);
        v.iter().flatten().for_each(|x| b.extend_from_slice(&x.to_le_bytes()));
        std::fs::write(p, b).unwrap();
    };
    let tag = format!("{}-{}", e.identity().variant.as_str(), &e.identity().model_sha256[..12]);
    let dims = e.dims();
    let t = Instant::now();
    let dvec = match cache.as_ref().and_then(|c| load_cached(&c.join(format!("docs-{tag}.f32")), doc_texts.len(), dims))
    {
        Some(v) => v,
        None => {
            let refs: Vec<&str> = doc_texts.iter().map(|s| s.as_str()).collect();
            let v = e.embed_documents(&refs)?;
            if let Some(c) = &cache {
                std::fs::create_dir_all(c)?;
                save(&c.join(format!("docs-{tag}.f32")), &v);
            }
            v
        }
    };
    let qvec: Vec<Vec<f32>> = qs.iter().map(|(_, t)| e.embed_query(t)).collect::<Result<_>>()?;
    eprintln!("embedded {} docs, {} queries in {:.1}s", dvec.len(), qvec.len(), t.elapsed().as_secs_f64());

    let reduce_dims: usize = a.num("reduce-dims", 0)?;
    let reducer = if reduce_dims > 0 { Some(e.reducer(reduce_dims)?) } else { None };
    let codes: Vec<Vec<u8>> = dvec.iter().map(|v| sign_bits(v)).collect();
    let i8codes: Option<Vec<Vec<i8>>> = reducer.as_ref().map(|r| dvec.iter().map(|v| r.code(v)).collect());
    let rescore: usize = a.num("rescore", 200)?;
    // For comparison: int8 of the full vector (dims bytes per chunk).
    let full8: Vec<Vec<i8>> = dvec.iter().map(|v| quantize_i8(v)).collect();

    // Optional reference ranking from another variant's cached vectors, to
    // report how much of float exact search's top 10 a scheme keeps.
    let mut schemes: BTreeMap<&str, (f64, f64)> = BTreeMap::new();
    let mut add = |name: &'static str, ranked: &[usize], rel: &HashMap<usize, f64>| {
        let n = ndcg10(ranked, rel);
        let relevant = rel.values().filter(|r| **r > 0.0).count().max(1) as f64;
        let hit = ranked.iter().take(100).filter(|d| rel.get(d).copied().unwrap_or(0.0) > 0.0).count() as f64;
        let s = schemes.entry(name).or_insert((0.0, 0.0));
        s.0 += n;
        s.1 += hit / relevant;
    };
    let mut overlap_bits = 0.0;
    let mut overlap_i8 = 0.0;
    for ((qid, _), q) in qs.iter().zip(&qvec) {
        let rel: HashMap<usize, f64> =
            qrels[qid].iter().filter_map(|(d, r)| doc_index.get(d.as_str()).map(|&i| (i, *r))).collect();
        let exact: Vec<f32> = dvec.iter().map(|d| dot(q, d)).collect();
        let exact_top = top_k(&exact, 100);
        add("float32 exact", &exact_top, &rel);
        let bits: Vec<f32> = codes.iter().map(|c| asymmetric_score(q, c)).collect();
        let bits_top = top_k(&bits, rescore.max(100));
        add("sign bits (asymmetric)", &bits_top[..100], &rel);
        overlap_bits += exact_top[..10].iter().filter(|d| bits_top[..10].contains(d)).count() as f64 / 10.0;
        // Bits, then exact float rescoring of the best `rescore` (an upper
        // bound for any int8 tier).
        let mut fl: Vec<(usize, f32)> = bits_top.iter().map(|&d| (d, exact[d])).collect();
        fl.sort_by(|x, y| y.1.partial_cmp(&x.1).unwrap().then(x.0.cmp(&y.0)));
        let fl: Vec<usize> = fl.iter().map(|x| x.0).collect();
        add("bits -> float rescore", &fl[..100.min(fl.len())], &rel);
        let mut f8: Vec<(usize, f32)> = bits_top.iter().map(|&d| (d, cosine_f32_i8(q, &full8[d]))).collect();
        f8.sort_by(|x, y| y.1.partial_cmp(&x.1).unwrap().then(x.0.cmp(&y.0)));
        let f8: Vec<usize> = f8.iter().map(|x| x.0).collect();
        add("bits -> int8 full-dim rescore", &f8[..100.min(f8.len())], &rel);
        if let (Some(r), Some(c8)) = (&reducer, &i8codes) {
            let qr = r.reduce(q);
            let alone: Vec<f32> = c8.iter().map(|c| cosine_f32_i8(&qr, c)).collect();
            add("int8 reduced alone", &top_k(&alone, 100), &rel);
            let mut rs: Vec<(usize, f32)> = bits_top.iter().map(|&d| (d, alone[d])).collect();
            rs.sort_by(|x, y| y.1.partial_cmp(&x.1).unwrap().then(x.0.cmp(&y.0)));
            let rs: Vec<usize> = rs.iter().map(|x| x.0).collect();
            add("bits -> int8 reduced rescore", &rs[..100.min(rs.len())], &rel);
            overlap_i8 += exact_top[..10].iter().filter(|d| rs[..10].contains(d)).count() as f64 / 10.0;
        }
    }
    let n = qs.len() as f64;
    println!("{}  docs {}  queries {}  rescore {}", e.identity(), dvec.len(), qs.len(), rescore);
    for (name, (nd, rc)) in &schemes {
        println!("{name:32} nDCG@10 {:.4}  recall@100 {:.4}", nd / n, rc / n);
    }
    println!(
        "top-10 overlap with float32 exact: bits {:.3}{}",
        overlap_bits / n,
        if reducer.is_some() { format!(", bits->int8 {:.3}", overlap_i8 / n) } else { String::new() }
    );
    if let Some(r) = &reducer {
        println!("reducer {}", r.id());
    }
    Ok(())
}
