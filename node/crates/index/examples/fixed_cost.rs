//! Fixed cost per file (measurement only; E2): the empty index, then N short files, bytes per
//! table/index from `dbstat`, so what each file costs apart from its text is visible.
//!
//! ```text
//! cargo run --release -p index --example fixed_cost -- [--files 2000] [--bytes 1500] [--vectors]
//! ```
//!
//! Prints the empty index (total and per object), then after N files of about `--bytes` bytes
//! (one chunk each, settled: WAL truncated), bytes per object, per file, and the index / source ratio.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, missing_docs)]

use index::*;
use rusqlite::Connection;
use std::sync::Arc;

fn arg(name: &str) -> Option<String> {
    let a: Vec<String> = std::env::args().collect();
    a.iter().position(|x| x == name).and_then(|i| a.get(i + 1).cloned())
}

fn objects(db: &std::path::Path) -> Vec<(String, i64, i64)> {
    let c = Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    index::keyword::register_tokenizer(&c).unwrap();
    let mut s = c.prepare("SELECT name, sum(pgsize), sum(payload) FROM dbstat GROUP BY name ORDER BY 2 DESC").unwrap();
    s.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().map(|r| r.unwrap()).collect()
}

fn splitmix(s: &mut u64) -> u64 {
    *s = s.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *s;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// Pseudo-prose: words drawn from a Zipf-ish vocabulary so terms repeat across files.
fn prose(seed: u64, bytes: usize) -> String {
    let mut s = seed;
    let mut out = String::new();
    while out.len() < bytes {
        let r = splitmix(&mut s);
        let u = ((r >> 8) % 4000).max(1) as f64;
        let rank = (4000.0 / (1.0 + u / 4.0)) as u64 + (r % 7);
        out.push_str(&format!("w{rank:x}ab "));
    }
    out
}

fn main() {
    let n: usize = arg("--files").unwrap_or("2000".into()).parse().unwrap();
    let bytes: usize = arg("--bytes").unwrap_or("1500".into()).parse().unwrap();
    let vectors = std::env::args().any(|a| a == "--vectors");
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("index.db");
    let vcfg =
        vectors.then(|| VectorConfig { model_id: "m".into(), model_rev: "1".into(), dim: 384, int8: None, hot: None });
    let opts = Options { vectors: vcfg, ..Options::default() };
    let idx = Index::open(&db, Arc::new(SimpleTokenizer), opts).unwrap();
    let src = idx.writer().source("/r").unwrap();
    idx.writer().settle().unwrap();
    let rep = idx.reader().unwrap().size_report().unwrap();
    println!("EMPTY total {} parts {:?}", rep.total(), rep.parts);
    for (n, b, _) in objects(&db) {
        println!("  empty  {n:<40} {b:>8}");
    }
    let mut source = 0u64;
    for i in 0..n {
        let text = prose(i as u64 + 1, bytes);
        source += text.len() as u64;
        let stat = FileStat { size: text.len() as u64, mtime_ns: 1_700_000_000_000_000_000 + i as i64 * 1_000_003 };
        let u = FileUpdate {
            source_id: src,
            rel_path: format!("notes/dir{}/file{i}.txt", i % 20),
            stat,
            content_hash: content_hash(text.as_bytes()),
            converter: "text".into(),
            converter_version: "1".into(),
            level: 0,
            store_text: false,
            chunks: vec![ChunkSpec { start: 0, end: text.len(), unit_kind: 0, unit_ref: None, level: 0, band: 0 }],
        };
        let mut p = idx.prepare(u, &text).unwrap();
        if vectors {
            for c in idx.chunks_needing_vectors(&p).unwrap() {
                let mut s = i as u64 * 1000 + c as u64;
                let v: Vec<f32> = (0..384).map(|_| ((splitmix(&mut s) >> 40) as f32) - 8e6).collect();
                idx.attach_vector(&mut p, c, &v).unwrap();
            }
        }
        idx.writer().index_file(&p).unwrap();
    }
    idx.writer().settle().unwrap();
    let rep = idx.reader().unwrap().size_report().unwrap();
    println!("FILES {n} source bytes {source} (avg {})", source / n as u64);
    println!(
        "total {} = {:.3}x source; per file {:.0} B",
        rep.total(),
        rep.total() as f64 / source as f64,
        rep.total() as f64 / n as f64
    );
    for (k, v) in &rep.parts {
        println!("  part {k:<14} {v:>10} {:>7.0} B/file", *v as f64 / n as f64);
    }
    for (n_, b, p) in objects(&db) {
        println!("  obj {n_:<40} {b:>10} {:>7.0} B/file  payload {p}", b as f64 / n as f64);
    }
}
