//! The phase 1 gates (RFC 0002 §11) measured on the shipped store:
//! size, query latency after writes, space after deleting half, memory.

use crate::corpus::{self, Class};
use crate::{cli_arg, mem};
use index::*;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub fn level_of(rel: &str) -> i64 {
    (index::hash64(rel.as_bytes()) % 8) as i64
}

pub fn update_for(src: SourceId, dir: &Path, f: &corpus::CorpusFile, stat: Option<FileStat>) -> FileUpdate {
    let level = level_of(&f.rel);
    let stat = stat.unwrap_or_else(|| stat_path(&dir.join(&f.rel)).unwrap());
    FileUpdate {
        source_id: src,
        rel_path: f.rel.clone(),
        stat,
        content_hash: content_hash(f.text.as_bytes()),
        converter: if f.class == Class::Html { "html".into() } else { "text".into() },
        converter_version: "1".into(),
        level,
        store_text: false,
        chunks: f
            .chunks
            .iter()
            .map(|&(s, e)| ChunkSpec { start: s, end: e, unit_kind: 0, unit_ref: None, level, band: level as u8 })
            .collect(),
    }
}

pub fn pct(v: &mut [f64], p: f64) -> f64 {
    if v.is_empty() {
        return 0.0;
    }
    v.sort_by(|a, b| a.total_cmp(b));
    v[((v.len() - 1) as f64 * p).round() as usize]
}

fn summary(name: &str, v: &mut [f64]) -> String {
    format!(
        "{name:28} n={:5}  p50 {:7.2} ms  p95 {:7.2} ms  p99 {:7.2} ms  max {:7.2} ms",
        v.len(),
        pct(v, 0.5),
        pct(v, 0.95),
        pct(v, 0.99),
        pct(v, 1.0)
    )
}

fn remove_db(p: &Path) {
    for suffix in ["", "-wal", "-shm"] {
        let mut s = p.as_os_str().to_owned();
        s.push(suffix);
        let _ = std::fs::remove_file(PathBuf::from(s));
    }
}

fn open(db: &Path) -> Index {
    Index::open(db, Arc::new(SimpleTokenizer), Options { key: crate::bench_key(), ..Options::default() }).unwrap()
}

pub fn print_sizes(r: &SizeReport) {
    let text = r.covered_text_bytes as f64;
    println!(
        "store: {} chunks, {} distinct texts, {} text bytes covered ({:.0} B/chunk), {} file bytes indexed",
        r.chunks,
        r.texts,
        r.covered_text_bytes,
        text / r.chunks.max(1) as f64,
        r.indexed_file_bytes
    );
    println!("{:12} {:>12} {:>10} {:>9}", "part", "bytes", "B/chunk", "x text");
    for (k, v) in &r.parts {
        println!("{k:12} {v:>12} {:>10.1} {:>9.4}", *v as f64 / r.chunks.max(1) as f64, *v as f64 / text);
    }
    let total = r.total();
    println!("{:12} {total:>12} {:>10.1} {:>9.4}", "TOTAL", total as f64 / r.chunks.max(1) as f64, total as f64 / text);
    println!("file {} bytes + wal {} bytes; free pages {} bytes", r.file_bytes, r.wal_bytes, r.free);
}

/// `build --corpus DIR --db PATH --chunks N`: ingests the corpus one file
/// per transaction and reports sizes and write costs.
pub fn build(args: &[String]) {
    let dir = PathBuf::from(cli_arg(args, "--corpus").expect("--corpus"));
    let db = PathBuf::from(cli_arg(args, "--db").expect("--db"));
    let n: usize = cli_arg(args, "--chunks").unwrap_or("100000".into()).parse().unwrap();
    remove_db(&db);
    let idx = open(&db);
    let src = idx.writer().source(dir.to_str().unwrap()).unwrap();
    let files = corpus::select(&dir, n);
    let t0 = Instant::now();
    let (mut prep_ms, mut tx_ms, mut per_chunk_us) = (Vec::new(), Vec::new(), Vec::new());
    let mut chunks = 0usize;
    for (class, rel) in &files {
        let f = corpus::load(&dir, *class, rel);
        if f.chunks.is_empty() {
            continue;
        }
        let u = update_for(src, &dir, &f, None);
        let t = Instant::now();
        let p = idx.prepare(u, &f.text).unwrap();
        prep_ms.push(t.elapsed().as_secs_f64() * 1e3);
        let t = Instant::now();
        idx.writer().index_file(&p).unwrap();
        let ms = t.elapsed().as_secs_f64() * 1e3;
        tx_ms.push(ms);
        per_chunk_us.push(ms * 1e3 / f.chunks.len() as f64);
        chunks += f.chunks.len();
    }
    let secs = t0.elapsed().as_secs_f64();
    idx.writer().checkpoint().unwrap();
    println!(
        "ingested {} files, {chunks} chunks in {secs:.1} s ({:.0} chunks/s, one transaction per file)",
        files.len(),
        chunks as f64 / secs
    );
    println!("{}", summary("prepare (no lock) per file", &mut prep_ms));
    println!("{}", summary("transaction per file", &mut tx_ms));
    println!(
        "transaction per chunk: p50 {:.0} us, p99 {:.0} us",
        pct(&mut per_chunk_us, 0.5),
        pct(&mut per_chunk_us, 0.99)
    );
    print_sizes(&idx.reader().unwrap().size_report().unwrap());
    let t = Instant::now();
    let r = idx.refresh_term_band(5, 5000, &|_| true).unwrap();
    println!("term_band refresh (df <= 5): {} terms, {} rows in {:.1} s", r.terms, r.rows, t.elapsed().as_secs_f64());
    idx.writer().checkpoint().unwrap();
    let rep = idx.reader().unwrap().size_report().unwrap();
    println!(
        "term_band projection: {} bytes ({:.4}x text)",
        rep.part("term_band"),
        rep.part("term_band") as f64 / rep.covered_text_bytes as f64
    );
}

fn query_set(dir: &Path, n: usize) -> Vec<String> {
    let files = corpus::select(dir, n);
    let mut q = crate::queries::beir_queries(150);
    q.extend(crate::queries::corpus_queries(dir, &files, 120, 60));
    q
}

/// Re-indexes one corpus file with an extra paragraph (an ordinary edit).
fn edit(idx: &Index, src: SourceId, dir: &Path, file: &(Class, String), k: usize) -> f64 {
    let mut f = corpus::load(dir, file.0, &file.1);
    f.text.push_str(&format!("\n\nEdited at step {k}: zqxedit{k} appended note."));
    f.chunks = crate::chunk::chunk(&f.text, file.0.chunk_chars());
    let stat = FileStat { size: f.text.len() as u64, mtime_ns: 1_000_000 + k as i64 };
    let u = update_for(src, dir, &f, Some(stat));
    let p = idx.prepare(u, &f.text).unwrap();
    let t = Instant::now();
    idx.writer().index_file(&p).unwrap();
    t.elapsed().as_secs_f64() * 1e3
}

/// `query --corpus DIR --db PATH --chunks N`: steady-state latency, latency
/// right after single-file updates, and latency under continuous ingestion.
pub fn query(args: &[String]) {
    let dir = PathBuf::from(cli_arg(args, "--corpus").expect("--corpus"));
    let db = PathBuf::from(cli_arg(args, "--db").expect("--db"));
    let n: usize = cli_arg(args, "--chunks").unwrap_or("100000".into()).parse().unwrap();
    let secs: u64 = cli_arg(args, "--secs").unwrap_or("10".into()).parse().unwrap();
    let idx = open(&db);
    let src = idx.reader().unwrap().source_id(dir.to_str().unwrap()).unwrap().expect("built from this corpus");
    let queries = query_set(&dir, n);
    let files = corpus::select(&dir, n);
    println!(
        "{} queries ({} BEIR questions, the rest identifiers and CJK)",
        queries.len(),
        crate::queries::beir_queries(150).len()
    );
    let run = |q: &str, level: i64| -> (f64, usize) {
        let t = Instant::now();
        let h = idx.reader().unwrap().keyword_search(q, level, 10).unwrap();
        (t.elapsed().as_secs_f64() * 1e3, h.len())
    };
    for q in &queries {
        run(q, 7);
    }
    let (mut all, mut lvl3, mut empty) = (Vec::new(), Vec::new(), 0);
    for q in &queries {
        let (ms, n) = run(q, 7);
        all.push(ms);
        empty += (n == 0) as usize;
        lvl3.push(run(q, 3).0);
    }
    println!("{}", summary("steady, all levels", &mut all.clone()));
    println!("{}", summary("steady, level <= 3", &mut lvl3));
    println!("queries with no hit: {empty}");
    // Query immediately after a single-file update, same queries in turn.
    let (mut after, mut upd, mut paired) = (Vec::new(), Vec::new(), Vec::new());
    for k in 0..400 {
        let file = &files[(k * 37) % files.len()];
        upd.push(edit(&idx, src, &dir, file, k));
        let i = k % queries.len();
        let (ms, _) = run(&queries[i], 7);
        after.push(ms);
        paired.push(ms / all[i].max(0.001));
    }
    println!("{}", summary("single-file update (txn)", &mut upd));
    println!("{}", summary("query right after update", &mut after));
    println!(
        "after/steady for the same query: median {:.2}x, p95 {:.2}x",
        pct(&mut paired, 0.5),
        pct(&mut paired, 0.95)
    );
    // Continuous ingestion with concurrent readers.
    let stop = Arc::new(AtomicBool::new(false));
    let lat = Arc::new(Mutex::new(Vec::new()));
    let mut threads = Vec::new();
    for t in 0..4 {
        let (idx, stop, lat, queries) = (idx.clone(), stop.clone(), lat.clone(), queries.clone());
        threads.push(std::thread::spawn(move || {
            let mut local = Vec::new();
            let mut i = t * 97;
            while !stop.load(Ordering::Relaxed) {
                let q = &queries[i % queries.len()];
                let t0 = Instant::now();
                idx.reader().unwrap().keyword_search(q, 7, 10).unwrap();
                local.push(t0.elapsed().as_secs_f64() * 1e3);
                i += 1;
            }
            lat.lock().unwrap().extend(local);
        }));
    }
    let t0 = Instant::now();
    let mut writes = 0;
    let mut wlat = Vec::new();
    let mut max_wal = 0u64;
    while t0.elapsed() < Duration::from_secs(secs) {
        max_wal = max_wal.max(total_bytes(&db).1);
        let file = &files[(writes * 53 + 11) % files.len()];
        wlat.push(edit(&idx, src, &dir, file, 10_000 + writes));
        writes += 1;
    }
    stop.store(true, Ordering::Relaxed);
    for t in threads {
        t.join().unwrap();
    }
    let mut lat = lat.lock().unwrap().clone();
    println!("{}", summary("4 readers during ingestion", &mut lat));
    println!("{}", summary(&format!("writer: {writes} file updates"), &mut wlat));
    println!("largest WAL during ingestion: {:.1} MiB", max_wal as f64 / 1048576.0);
}

fn total_bytes(db: &Path) -> (u64, u64) {
    let f = std::fs::metadata(db).map(|m| m.len()).unwrap_or(0);
    let mut w = db.as_os_str().to_owned();
    w.push("-wal");
    (f, std::fs::metadata(PathBuf::from(w)).map(|m| m.len()).unwrap_or(0))
}

/// `delete-half --db PATH --work DIR`: on a copy, deletes every other file,
/// then compacts, reporting sizes and costs at each step.
pub fn delete_half(args: &[String]) {
    let src_db = PathBuf::from(cli_arg(args, "--db").expect("--db"));
    let work = PathBuf::from(cli_arg(args, "--work").expect("--work"));
    let db = work.join("delete-half.db");
    remove_db(&db);
    {
        let idx = open(&src_db);
        idx.writer().checkpoint().unwrap();
    }
    std::fs::copy(&src_db, &db).unwrap();
    let idx = open(&db);
    let before = idx.reader().unwrap().size_report().unwrap();
    println!(
        "before: file {} bytes, keyword {} bytes, total in use {}",
        before.file_bytes,
        before.part("keyword"),
        before.total()
    );
    let mut ids = Vec::new();
    let mut after = 0;
    loop {
        let page = idx.reader().unwrap().ledger_page(None, after, 1000).unwrap();
        if page.is_empty() {
            break;
        }
        after = page.last().unwrap().file_id;
        ids.extend(page.iter().map(|f| f.file_id));
    }
    let mut del_ms = Vec::new();
    let t0 = Instant::now();
    for id in ids.iter().step_by(2) {
        let t = Instant::now();
        idx.writer().delete_file(*id).unwrap();
        del_ms.push(t.elapsed().as_secs_f64() * 1e3);
    }
    println!("deleted {} of {} files in {:.1} s", del_ms.len(), ids.len(), t0.elapsed().as_secs_f64());
    println!("{}", summary("delete_file transaction", &mut del_ms));
    idx.writer().checkpoint().unwrap();
    let show = |label: &str| {
        let r = idx.reader().unwrap().size_report().unwrap();
        let (f, w) = total_bytes(&db);
        println!(
            "{label:34} file {:>11}  wal {:>9}  in use {:>11}  keyword {:>11}  free pages {:>11}  ({:.1}% of original file)",
            f,
            w,
            r.total(),
            r.part("keyword"),
            r.free,
            100.0 * f as f64 / before.file_bytes as f64
        );
        r
    };
    let t = Instant::now();
    let rb = idx.refresh_term_band(5, 5000, &|_| true).unwrap();
    println!("term_band refreshed for the remaining corpus: {} rows, {:.1} s", rb.rows, t.elapsed().as_secs_f64());
    idx.writer().checkpoint().unwrap();
    show("after deletes, no compaction");
    // Bounded steps, as the governor would run them.
    let t = Instant::now();
    let mut steps = 0;
    let mut last = u64::MAX;
    loop {
        let st = Instant::now();
        idx.writer().compact(Compaction::Step { pages: 256 }).unwrap();
        steps += 1;
        let kw = idx.reader().unwrap().size_report().unwrap().part("keyword");
        if steps % 20 == 0 {
            println!("  step {steps}: {:.0} ms, keyword {kw}", st.elapsed().as_secs_f64() * 1e3);
        }
        if kw >= last || steps >= 400 {
            break;
        }
        last = kw;
    }
    println!("{steps} compaction steps of 256 pages: {:.1} s total", t.elapsed().as_secs_f64());
    show("after incremental steps");
    let t = Instant::now();
    idx.writer().compact(Compaction::Full).unwrap();
    println!("full compaction: {:.1} s", t.elapsed().as_secs_f64());
    show("after full compaction");
    let t = Instant::now();
    idx.writer().vacuum().unwrap();
    println!("VACUUM: {:.1} s", t.elapsed().as_secs_f64());
    let r = show("after VACUUM");
    print_sizes(&r);
}

/// `memory --db PATH --corpus DIR --chunks N`: run in a fresh process; reports
/// peak RSS, Rust heap and SQLite heap after queries and updates.
pub fn memory(args: &[String]) {
    let dir = PathBuf::from(cli_arg(args, "--corpus").expect("--corpus"));
    let db = PathBuf::from(cli_arg(args, "--db").expect("--db"));
    let n: usize = cli_arg(args, "--chunks").unwrap_or("100000".into()).parse().unwrap();
    let queries = query_set(&dir, n);
    let files = corpus::select(&dir, n);
    let base = mem::snapshot();
    let idx = open(&db);
    let src = idx.reader().unwrap().source_id(dir.to_str().unwrap()).unwrap().unwrap();
    for _ in 0..2 {
        for q in &queries {
            idx.reader().unwrap().keyword_search(q, 7, 10).unwrap();
        }
    }
    for k in 0..100 {
        edit(&idx, src, &dir, &files[(k * 37) % files.len()], 50_000 + k);
    }
    // Four concurrent readers, the pool's default.
    std::thread::scope(|s| {
        for t in 0..4 {
            let (idx, queries) = (&idx, &queries);
            s.spawn(move || {
                for q in queries.iter().skip(t) {
                    idx.reader().unwrap().keyword_search(q, 7, 10).unwrap();
                }
            });
        }
    });
    let after = mem::snapshot();
    let r = idx.reader().unwrap().size_report().unwrap();
    println!("chunks {}, db {} bytes", r.chunks, r.file_bytes);
    println!("before open: {base}");
    println!("after work:  {after}");
}

/// `qprof --corpus DIR --db PATH --chunks N`: per-query work counters for the
/// slowest queries.
pub fn qprof(args: &[String]) {
    let dir = PathBuf::from(cli_arg(args, "--corpus").expect("--corpus"));
    let db = PathBuf::from(cli_arg(args, "--db").expect("--db"));
    let n: usize = cli_arg(args, "--chunks").unwrap_or("100000".into()).parse().unwrap();
    let idx = open(&db);
    let queries = query_set(&dir, n);
    for q in &queries {
        idx.reader().unwrap().keyword_search(q, 7, 10).unwrap();
    }
    let mut rows = Vec::new();
    let mut tot = (0u64, 0u64, 0u64, 0u64, 0f64);
    for q in &queries {
        index::keyword::fts5::probe::take();
        let t = Instant::now();
        let r = idx.reader().unwrap();
        let nt = r.query_terms(q).len();
        r.keyword_search(q, 7, 10).unwrap();
        let ms = t.elapsed().as_secs_f64() * 1e3;
        let c = index::keyword::fts5::probe::take();
        tot = (tot.0 + c.0, tot.1 + c.1, tot.2 + c.2, tot.3 + c.3, tot.4 + ms);
        rows.push((ms, nt, c, q.clone()));
    }
    rows.sort_by(|a, b| b.0.total_cmp(&a.0));
    let k = queries.len() as f64;
    println!(
        "mean per query: {:.1} ms, refills {:.0}, rows {:.0}, scored {:.0}, visibility {:.0}",
        tot.4 / k,
        tot.0 as f64 / k,
        tot.1 as f64 / k,
        tot.2 as f64 / k,
        tot.3 as f64 / k
    );
    for (ms, nt, c, q) in rows.iter().take(8) {
        let q: String = q.chars().take(60).collect();
        println!("{ms:7.1} ms terms {nt:3} refills {:6} rows {:7} scored {:6} vis {:5}  {q}", c.0, c.1, c.2, c.3);
    }
}
