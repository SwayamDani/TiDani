//! Keyword-index variants measured side by side on the same corpus (open
//! question 1 of RFC 0002 §3.2): FTS5 at each detail level, FTS5 without
//! positions plus term-frequency bucket tokens, and the cost of a per-chunk
//! forward term list (what exact `term_band` maintenance would need without
//! a keyword index that can enumerate a chunk's terms).

use crate::corpus::{self, Class};
use index::{SimpleTokenizer, Tokenizer};
use rusqlite::Connection;
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Instant;

pub fn table_sizes(conn: &Connection) -> Vec<(String, i64)> {
    let mut s = conn.prepare("SELECT name, sum(pgsize) FROM dbstat GROUP BY name ORDER BY 2 DESC").unwrap();
    s.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(|r| r.unwrap()).collect()
}

fn varint_len(mut v: u64) -> usize {
    let mut n = 1;
    while v >= 0x80 {
        v >>= 7;
        n += 1;
    }
    n
}

pub fn run(args: &[String]) {
    let dir = PathBuf::from(crate::cli_arg(args, "--corpus").expect("--corpus DIR"));
    let work = PathBuf::from(crate::cli_arg(args, "--work").expect("--work DIR"));
    let n: usize = crate::cli_arg(args, "--chunks").unwrap_or("100000".into()).parse().unwrap();
    let only_class = crate::cli_arg(args, "--class");
    std::fs::create_dir_all(&work).unwrap();
    let tok = SimpleTokenizer;

    let variants = [
        ("none", "detail=none"),
        ("column", "detail=column"),
        ("full", "detail=full"),
        ("none_tf2", "detail=none"),
        ("none_tf4", "detail=none"),
        ("none_tf8", "detail=none"),
        ("none_cjk1", "detail=none"),
    ];
    let mut conns: Vec<Connection> = variants
        .iter()
        .map(|(name, detail)| {
            let p = work.join(format!("variant-{name}.db"));
            let _ = std::fs::remove_file(&p);
            let c = Connection::open(&p).unwrap();
            index::keyword::register_tokenizer(&c).unwrap();
            c.execute_batch(&format!(
                "PRAGMA journal_mode=OFF; PRAGMA synchronous=OFF; PRAGMA page_size=4096;
                 CREATE VIRTUAL TABLE lexical USING fts5(t, content='', contentless_delete=1, {detail}, tokenize='terms');
                 BEGIN;"
            ))
            .unwrap();
            c
        })
        .collect();
    // Forward lists and term_band, built in the 'none' database for measurement.
    conns[0]
        .execute_batch(
            "CREATE TABLE fwd (text_id INTEGER PRIMARY KEY, terms BLOB);
             CREATE TABLE term_band (term_hash INTEGER, band INTEGER, df INTEGER, PRIMARY KEY (term_hash, band)) WITHOUT ROWID;
             CREATE TABLE term_band_id (term_id INTEGER, band INTEGER, df INTEGER, PRIMARY KEY (term_id, band)) WITHOUT ROWID;",
        )
        .unwrap();

    let mut dict: HashMap<String, u32> = HashMap::new();
    let mut band_df: HashMap<(u64, u8), u32> = HashMap::new();
    let mut band_df_id: HashMap<(u32, u8), u32> = HashMap::new();
    let (mut text_bytes, mut chunks, mut postings, mut tf_extra) = (0usize, 0usize, 0usize, 0usize);
    let mut per_class: HashMap<Class, (usize, usize)> = HashMap::new();
    let t0 = Instant::now();
    let mut terms: Vec<String> = Vec::new();
    for (class, rel) in corpus::select(&dir, n) {
        if let Some(c) = &only_class {
            if c != class.name() {
                continue;
            }
        }
        let f = corpus::load(&dir, class, &rel);
        // Levels are per file; 8 bands.
        let band = (index::hash64(rel.as_bytes()) % 8) as u8;
        for &(s, e) in &f.chunks {
            let text = &f.text[s..e];
            chunks += 1;
            text_bytes += text.len();
            let pc = per_class.entry(class).or_default();
            pc.0 += 1;
            pc.1 += text.len();
            terms.clear();
            tok.tokenize(text, &mut |t| terms.push(t.to_owned()));
            let joined = terms.join(" ");
            let id = chunks as i64;
            for c in &conns[..3] {
                c.execute("INSERT INTO lexical(rowid, t) VALUES (?1, ?2)", rusqlite::params![id, joined]).unwrap();
            }
            let mut tf: HashMap<&str, u32> = HashMap::new();
            for t in &terms {
                *tf.entry(t.as_str()).or_default() += 1;
            }
            postings += tf.len();
            // tf bucket tokens: "t\u{1}" when tf >= 2, "t\u{2}" when tf >= 4,
            // "t\u{3}" when tf >= 8, for caps 2, 4 and 8.
            // Single CJK characters indexed alongside the bigrams.
            {
                let mut with_uni = joined.clone();
                for ch in text.chars().filter(|c| matches!(*c as u32, 0x3040..=0x30FF | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0x20000..=0x2FA1F)) {
                    with_uni.push(' ');
                    with_uni.push(ch);
                }
                conns[6]
                    .execute("INSERT INTO lexical(rowid, t) VALUES (?1, ?2)", rusqlite::params![id, with_uni])
                    .unwrap();
            }
            for (vi, cap) in [(3usize, 1u32), (4, 2), (5, 3)] {
                let mut with_buckets = joined.clone();
                for (t, &f) in &tf {
                    let mut b = 1;
                    while f >= (1 << b) && b <= cap {
                        with_buckets.push(' ');
                        with_buckets.push_str(t);
                        with_buckets.push(char::from(b as u8));
                        if cap == 3 {
                            tf_extra += 1;
                        }
                        b += 1;
                    }
                }
                conns[vi]
                    .execute("INSERT INTO lexical(rowid, t) VALUES (?1, ?2)", rusqlite::params![id, with_buckets])
                    .unwrap();
            }
            let mut ids: Vec<u32> = Vec::with_capacity(tf.len());
            for t in tf.keys() {
                let next = dict.len() as u32;
                let tid = *dict.entry((*t).to_owned()).or_insert(next);
                ids.push(tid);
                *band_df.entry((tok.term_hash(t), band)).or_default() += 1;
                *band_df_id.entry((tid, band)).or_default() += 1;
            }
            ids.sort_unstable();
            let mut blob = Vec::new();
            let mut prev = 0u32;
            for i in ids {
                let mut d = (i - prev) as u64;
                prev = i;
                while d >= 0x80 {
                    blob.push((d as u8) | 0x80);
                    d >>= 7;
                }
                blob.push(d as u8);
            }
            conns[0].execute("INSERT INTO fwd VALUES (?1, ?2)", rusqlite::params![id, blob]).unwrap();
            if chunks % 5000 == 0 {
                for c in &conns {
                    c.execute_batch("COMMIT; BEGIN;").unwrap();
                }
            }
        }
    }
    {
        let c = &conns[0];
        let mut ins = c.prepare("INSERT INTO term_band VALUES (?1, ?2, ?3)").unwrap();
        for ((h, b), df) in &band_df {
            ins.execute(rusqlite::params![*h as i64, *b, *df]).unwrap();
        }
        let mut ins = c.prepare("INSERT INTO term_band_id VALUES (?1, ?2, ?3)").unwrap();
        for ((h, b), df) in &band_df_id {
            ins.execute(rusqlite::params![*h, *b, *df]).unwrap();
        }
    }
    for c in conns.iter_mut() {
        c.execute_batch("COMMIT; INSERT INTO lexical(lexical) VALUES('optimize');").unwrap();
    }
    let _ = varint_len(0);
    println!(
        "corpus: {chunks} chunks, {text_bytes} text bytes ({:.0} B/chunk), {} distinct terms, {postings} postings ({:.1}/chunk), tf-bucket extra postings {tf_extra} ({:.1}/chunk); build {:.1}s",
        text_bytes as f64 / chunks as f64,
        dict.len(),
        postings as f64 / chunks as f64,
        tf_extra as f64 / chunks as f64,
        t0.elapsed().as_secs_f64()
    );
    for (class, (c, b)) in &per_class {
        println!("  {}: {c} chunks, {b} bytes", class.name());
    }
    for ((name, _), c) in variants.iter().zip(&conns) {
        let sizes = table_sizes(c);
        let lex: i64 = sizes.iter().filter(|(n, _)| n.starts_with("lexical")).map(|x| x.1).sum();
        println!(
            "fts5 {name:8}: {lex:>11} bytes  {:6.1} B/chunk  {:.4}x text",
            lex as f64 / chunks as f64,
            lex as f64 / text_bytes as f64
        );
        for (t, b) in &sizes {
            if t.starts_with("lexical") {
                println!("    {t:24} {b:>11}");
            }
        }
        if *name == "none" {
            for (t, b) in &sizes {
                if !t.starts_with("lexical") && !t.starts_with("sqlite") {
                    println!(
                        "  side {t:20} {b:>11} bytes {:6.1} B/chunk {:.4}x text",
                        *b as f64 / chunks as f64,
                        *b as f64 / text_bytes as f64
                    );
                }
            }
        }
    }
}
