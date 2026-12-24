//! Bench tool for the ingest crate (README, "Design notes"). Not shipped.
//!
//! ```text
//! ingest-bench chunk-stats   --model-dir D --root DIR [--budgets 200,300,400,500]
//!                            [--files-out LIST] [--check-additive]
//! ingest-bench throughput    --file F [--model-dir D] [--budget 400] [--additive] [--repeat 3]
//! ingest-bench passage-eval  --model-dir D --corpus DIR --questions Q.jsonl
//!                            [--budget 400] [--max-bytes 600] [--threads 2]
//! ```

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, missing_docs)]

use embed::{Embedder, Options, Variant};
use ingest::admission::{Admission, TextEncoding};
use ingest::chunker::{Chunk, Chunker, ChunkerConfig};
use ingest::document::{self, Format};
use ingest::passage::{select, select_dense, PassageOptions};
use ingest::tokens::{EmbedderCounter, HeuristicCounter, TokenCounter};
use std::collections::{BTreeMap, HashMap};
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

type R<T> = std::result::Result<T, Box<dyn std::error::Error>>;

struct Args(HashMap<String, String>);

impl Args {
    fn parse(rest: &[String]) -> Args {
        let mut m = HashMap::new();
        let mut i = 0;
        while i < rest.len() {
            let k = rest[i].trim_start_matches("--").to_string();
            if i + 1 < rest.len() && !rest[i + 1].starts_with("--") {
                m.insert(k, rest[i + 1].clone());
                i += 2;
            } else {
                m.insert(k, "true".into());
                i += 1;
            }
        }
        Args(m)
    }
    fn get(&self, k: &str) -> Option<&str> {
        self.0.get(k).map(String::as_str)
    }
    fn req(&self, k: &str) -> R<&str> {
        self.get(k).ok_or_else(|| format!("missing --{k}").into())
    }
    fn num(&self, k: &str, d: usize) -> usize {
        self.get(k).map(|v| v.parse().unwrap()).unwrap_or(d)
    }
    fn flag(&self, k: &str) -> bool {
        self.get(k).is_some()
    }
}

fn load(dir: &str, threads: usize) -> R<Embedder> {
    let mut o = Options::new(threads);
    o.variant = Variant::Int8;
    Ok(Embedder::load(dir, o)?)
}

/// Peak resident set (VmHWM) in KiB.
fn vm_hwm_kib() -> u64 {
    let s = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    s.lines()
        .find(|l| l.starts_with("VmHWM:"))
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|v| v.parse().ok())
        .unwrap_or(0)
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = rd.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let p = e.path();
        let Ok(ft) = e.file_type() else { continue };
        if ft.is_dir() {
            walk(&p, out);
        } else if ft.is_file() {
            out.push(p);
        }
    }
}

fn chunk_with<C: TokenCounter>(text: &str, format: &Format, budget: usize, c: C) -> R<Vec<Chunk>> {
    let ch = Chunker::new(config(budget)?, c)?;
    Ok(ch.chunks(text, document::parse(text, format)).collect::<ingest::Result<Vec<_>>>()?)
}

/// The default configuration at `budget`; `INGEST_CONTEXT_RESERVE` overrides
/// the context reserve (needed for budgets above 478 with a 510-token model).
fn config(budget: usize) -> R<ChunkerConfig> {
    let mut cfg = ChunkerConfig::with_budget(budget);
    if let Ok(r) = std::env::var("INGEST_CONTEXT_RESERVE") {
        cfg.context_reserve = r.parse()?;
    }
    Ok(cfg)
}

fn pct(v: &[u32], p: f64) -> u32 {
    if v.is_empty() {
        return 0;
    }
    v[((v.len() - 1) as f64 * p).round() as usize]
}

fn chunk_stats(a: &Args) -> R<()> {
    let e = load(a.req("model-dir")?, 1)?;
    let root = PathBuf::from(a.req("root")?);
    let budgets: Vec<usize> =
        a.get("budgets").unwrap_or("200,300,400,500").split(',').map(|s| s.parse().unwrap()).collect();
    let adm = Admission::default();
    let mut files = Vec::new();
    walk(&root, &mut files);
    let mut admitted: Vec<(PathBuf, String, Format)> = Vec::new();
    let mut refused: BTreeMap<&'static str, usize> = BTreeMap::new();
    for f in &files {
        let rel = f.strip_prefix(&root).unwrap();
        match adm.check_file(&root, rel)? {
            Err(r) => *refused.entry(r.reason()).or_default() += 1,
            Ok(ad) if ad.class.needs_converter() => *refused.entry("needs_converter").or_default() += 1,
            Ok(ad) if !matches!(ad.encoding, TextEncoding::Utf8) => *refused.entry("needs_decoding").or_default() += 1,
            Ok(_) => {
                let Ok(text) = std::fs::read_to_string(f) else {
                    *refused.entry("not_utf8").or_default() += 1;
                    continue;
                };
                admitted.push((f.clone(), text, Format::for_path(rel)));
            }
        }
    }
    let bytes: usize = admitted.iter().map(|x| x.1.len()).sum();
    println!("files seen {}, chunked {} ({} bytes), not chunked {:?}", files.len(), admitted.len(), bytes, refused);
    if let Some(out) = a.get("files-out") {
        let mut w = std::fs::File::create(out)?;
        for (p, _, _) in &admitted {
            writeln!(w, "{}", p.display())?;
        }
    }
    let counter = EmbedderCounter::new(&e)?;
    let total_tokens: usize = admitted.iter().map(|(_, t, _)| counter.count(t).unwrap()).sum();
    println!("model tokens in the chunked text: {total_tokens}");
    println!("| budget | chunks | tokens mean | p10 | p50 | p90 | max | <50% full | forced splits | section unit_ref bytes/chunk | secs |");
    println!("|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|");
    for &b in &budgets {
        let t0 = Instant::now();
        let mut toks: Vec<u32> = Vec::new();
        let mut forced = 0;
        let mut ref_bytes = 0usize;
        let mut mismatched = 0;
        let mut forced_files: BTreeMap<String, usize> = BTreeMap::new();
        for (path, text, fmt) in &admitted {
            let cs = chunk_with(text, fmt, b, &counter)?;
            let nf = cs.iter().filter(|c| c.forced_split).count();
            if nf > 0 {
                forced_files.insert(path.display().to_string(), nf);
            }
            if a.flag("check-additive") {
                let add = chunk_with(text, fmt, b, EmbedderCounter::new(&e)?.assume_additive(true))?;
                if add != cs {
                    mismatched += 1;
                }
            }
            for c in &cs {
                toks.push(c.tokens);
                forced += usize::from(c.forced_split);
                if let (5, Some(r)) = c.unit_ref(text) {
                    ref_bytes += r.len();
                }
            }
        }
        let secs = t0.elapsed().as_secs_f64();
        toks.sort_unstable();
        let n = toks.len().max(1);
        let mean = toks.iter().map(|&t| t as f64).sum::<f64>() / n as f64;
        let under = toks.iter().filter(|&&t| (t as usize) * 2 < b).count();
        println!(
            "| {b} | {} | {mean:.1} | {} | {} | {} | {} | {:.1}% | {forced} | {:.1} | {secs:.1} |",
            toks.len(),
            pct(&toks, 0.1),
            pct(&toks, 0.5),
            pct(&toks, 0.9),
            toks.last().copied().unwrap_or(0),
            under as f64 * 100.0 / n as f64,
            ref_bytes as f64 / n as f64,
        );
        if a.flag("show-forced") {
            for (f, n) in &forced_files {
                println!("  forced {n}: {f}");
            }
        }
        if a.flag("check-additive") {
            println!("  additive assumption: {mismatched} of {} files chunk differently", admitted.len());
        }
    }
    Ok(())
}

fn throughput(a: &Args) -> R<()> {
    let path = a.req("file")?;
    let budget = a.num("budget", 400);
    let repeat = a.num("repeat", 3);
    let hwm0 = vm_hwm_kib();
    let e = match a.get("model-dir") {
        Some(d) => Some(load(d, 1)?),
        None => None,
    };
    let hwm_model = vm_hwm_kib();
    let text = std::fs::read_to_string(path)?;
    let hwm_text = vm_hwm_kib();
    let fmt = Format::for_path(Path::new(path));
    let mb = text.len() as f64 / 1e6;
    for r in 0..repeat {
        let t0 = Instant::now();
        let (n, tokens) = match &e {
            Some(e) => {
                let c = EmbedderCounter::new(e)?.assume_additive(a.flag("additive"));
                count_stream(&text, &fmt, budget, c)?
            }
            None => count_stream(&text, &fmt, budget, HeuristicCounter::default())?,
        };
        let s = t0.elapsed().as_secs_f64();
        println!("run {r}: {mb:.1} MB, {n} chunks, {tokens} tokens, {s:.2} s, {:.2} MB/s", mb / s);
    }
    println!(
        "VmHWM KiB: start {hwm0}, after model {hwm_model}, after reading file {hwm_text}, after chunking {} (chunking adds {} KiB over the loaded file)",
        vm_hwm_kib(),
        vm_hwm_kib().saturating_sub(hwm_text)
    );
    Ok(())
}

/// Streams the chunks without keeping them.
fn count_stream<C: TokenCounter>(text: &str, fmt: &Format, budget: usize, c: C) -> R<(usize, u64)> {
    let ch = Chunker::new(config(budget)?, c)?;
    let mut n = 0;
    let mut tokens = 0u64;
    for c in ch.chunks(text, document::parse(text, fmt)) {
        let c = c?;
        n += 1;
        tokens += c.tokens as u64;
    }
    Ok((n, tokens))
}

fn passage_eval(a: &Args) -> R<()> {
    let e = load(a.req("model-dir")?, a.num("threads", 2))?;
    let corpus = PathBuf::from(a.req("corpus")?);
    let budget = a.num("budget", 400);
    let max_bytes = a.num("max-bytes", 600);
    let counter = EmbedderCounter::new(&e)?;
    let f = std::io::BufReader::new(std::fs::File::open(a.req("questions")?)?);
    let mut cache: HashMap<String, Option<(String, Vec<Chunk>, bool)>> = HashMap::new();
    let (mut cases, mut kw_ok, mut dense_ok) = (0usize, 0usize, 0usize);
    let (mut answers_in_file, mut answers_split) = (0usize, 0usize);
    let (mut kw_bytes, mut dense_bytes, mut chunk_bytes) = (0usize, 0usize, 0usize);
    let (mut kw_whole, mut questions) = (0usize, 0usize);
    let mut kw_fail = Vec::new();
    for line in f.lines() {
        let q: serde_json::Value = serde_json::from_str(&line?)?;
        if q["vertical"] == "tabular" {
            continue;
        }
        let question = q["question"].as_str().unwrap_or("");
        let answers: Vec<&str> =
            q["answers"].as_array().map(|v| v.iter().filter_map(|x| x.as_str()).collect()).unwrap_or_default();
        let mut counted = false;
        for file in q["files"].as_array().into_iter().flatten() {
            let rel = file.as_str().unwrap_or("");
            let entry = cache.entry(rel.to_string()).or_insert_with(|| {
                let p = corpus.join(rel);
                let fmt = Format::for_path(Path::new(rel));
                let class = ingest::FileClass::from_path(Path::new(rel));
                if class.needs_converter() || class == ingest::FileClass::Data {
                    return None;
                }
                let text = std::fs::read_to_string(&p).ok()?;
                let code = matches!(fmt, Format::Code { .. });
                let cs = chunk_with(&text, &fmt, budget, &counter).ok()?;
                Some((text, cs, code))
            });
            let Some((text, chunks, code)) = entry else {
                continue;
            };
            for ans in &answers {
                if !text.contains(ans) {
                    continue;
                }
                answers_in_file += 1;
                let holders: Vec<&Chunk> = chunks.iter().filter(|c| c.text(text).contains(ans)).collect();
                if holders.is_empty() {
                    answers_split += 1;
                }
                if !counted {
                    questions += 1;
                    counted = true;
                }
                for c in holders {
                    let ct = c.text(text);
                    let opts = PassageOptions { max_bytes, code: *code };
                    cases += 1;
                    chunk_bytes += ct.len();
                    let s = select(ct, question, &opts);
                    kw_bytes += s.bytes();
                    kw_whole += usize::from(s.whole);
                    if s.texts(ct).iter().any(|t| t.contains(ans)) {
                        kw_ok += 1;
                    } else {
                        kw_fail.push(format!("{} {:?} in {rel}", q["id"], ans));
                    }
                    let qv = e.embed_query(question)?;
                    let d = select_dense(ct, question, &opts, &qv, |texts| {
                        e.embed_documents(texts).map_err(|err| ingest::Error::Counter(err.to_string()))
                    })?;
                    dense_bytes += d.bytes();
                    if d.texts(ct).iter().any(|t| t.contains(ans)) {
                        dense_ok += 1;
                    }
                }
            }
        }
    }
    let n = cases.max(1) as f64;
    println!("questions with an answer string in a chunkable text file: {questions}");
    println!("answer occurrences in those files: {answers_in_file}; split across a chunk boundary (in no chunk): {answers_split}");
    println!("(question, chunk holding the answer) cases: {cases}");
    println!(
        "keyword: answer kept {kw_ok}/{cases} = {:.1}%; mean bytes returned {:.0} vs chunk {:.0} ({:.1}%); returned whole {kw_whole}",
        kw_ok as f64 * 100.0 / n,
        kw_bytes as f64 / n,
        chunk_bytes as f64 / n,
        kw_bytes as f64 * 100.0 / chunk_bytes.max(1) as f64
    );
    println!(
        "dense+keyword: answer kept {dense_ok}/{cases} = {:.1}%; mean bytes returned {:.0} ({:.1}%)",
        dense_ok as f64 * 100.0 / n,
        dense_bytes as f64 / n,
        dense_bytes as f64 * 100.0 / chunk_bytes.max(1) as f64
    );
    for f in kw_fail {
        println!("  keyword miss: {f}");
    }
    Ok(())
}

fn main() -> R<()> {
    let args: Vec<String> = std::env::args().collect();
    let a = Args::parse(&args[2.min(args.len())..]);
    match args.get(1).map(String::as_str) {
        Some("chunk-stats") => chunk_stats(&a),
        Some("throughput") => throughput(&a),
        Some("passage-eval") => passage_eval(&a),
        _ => Err("usage: ingest-bench chunk-stats|throughput|passage-eval ...".into()),
    }
}
