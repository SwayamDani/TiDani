//! Interrupted transactions: the process dies inside a write, and the index
//! afterwards holds the old state or the new one, never a mix.
//!
//! The parent test re-runs this test binary as a child process (selecting the
//! `crash_child` test through an environment variable), lets it write, and
//! kills it or has it abort mid-transaction.

mod common;
use common::*;
use index::*;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

const CHILD: &str = "INDEX_CRASH_CHILD";
const FILES: usize = 6;
const PARAS: usize = 40;

fn word(mut n: usize) -> String {
    let mut w = String::from("z");
    loop {
        w.push((b'a' + (n % 26) as u8) as char);
        n /= 26;
        if n == 0 {
            return w;
        }
    }
}

/// Generation `g` of file `i`: every paragraph carries the generation's word.
fn content(i: usize, g: usize) -> String {
    (0..PARAS)
        .map(|p| {
            let filler: String = (0..40).map(|k| word(g * 7919 + i * 131 + p * 17 + k) + " ").collect();
            format!("{} {} para{} {}", word(1_000_000 + g), word(2_000_000 + i), word(p), filler)
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

fn update(src: SourceId, i: usize, g: usize) -> (FileUpdate, String) {
    let text = content(i, g);
    let mut u =
        update_for(src, &format!("f{i}.md"), &text, FileStat { size: text.len() as u64, mtime_ns: g as i64 }, 0, false);
    for c in &mut u.chunks {
        c.unit_ref = Some(format!("gen{g}"));
    }
    (u, text)
}

fn small_cache() -> Options {
    // A tiny page cache makes SQLite spill dirty pages to the WAL before
    // COMMIT, so a crash leaves uncommitted frames behind.
    Options { writer_cache_kib: 64, key: common::test_key(), ..Options::default() }
}

#[test]
fn crash_child() {
    let Ok(spec) = std::env::var(CHILD) else {
        return;
    };
    let (mode, db) = spec.split_once(':').unwrap();
    let idx = Index::open(db, Arc::new(SimpleTokenizer), small_cache()).unwrap();
    let src = idx.writer().source("/corpus").unwrap();
    match mode {
        "abort" => {
            let (u, t) = update(src, 0, 2);
            let p = idx.prepare(u, &t).unwrap();
            let mut w = idx.writer();
            let _: Result<()> = w.transaction(|tx| {
                tx.index_file(&p)?;
                let (u, t) = update(src, 1, 2);
                tx.index_file(&idx.prepare(u, &t)?)?;
                std::process::abort();
            });
        }
        "loop" => {
            let mut g = std::env::var("START_GEN").unwrap().parse::<usize>().unwrap();
            loop {
                for i in 0..FILES {
                    let (u, t) = update(src, i, g);
                    let p = idx.prepare(u, &t).unwrap();
                    idx.writer().index_file(&p).unwrap();
                }
                g += 1;
            }
        }
        _ => panic!("unknown mode"),
    }
}

fn spawn(mode: &str, db: &std::path::Path, start_gen: usize) -> std::process::Child {
    Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "crash_child", "--nocapture"])
        .env(CHILD, format!("{mode}:{}", db.display()))
        .env("START_GEN", start_gen.to_string())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap()
}

/// Every file's chunks belong to one generation, there are exactly PARAS of
/// them, and the keyword index agrees with the chunks table.
fn check_generations(db: &std::path::Path) -> Vec<usize> {
    check_consistency(db);
    let idx =
        Index::open(db, Arc::new(SimpleTokenizer), Options { key: common::test_key(), ..Options::default() }).unwrap();
    let r = idx.reader().unwrap();
    let c = common::open_db(db);
    let mut gens = Vec::new();
    for i in 0..FILES {
        let refs: Vec<String> = c
            .prepare("SELECT DISTINCT c.unit_ref FROM chunks c JOIN files f USING (file_id) WHERE f.rel_path = ?1")
            .unwrap()
            .query_map([format!("f{i}.md")], |r| r.get(0))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        assert_eq!(refs.len(), 1, "file {i} mixes generations {refs:?}");
        let g: usize = refs[0].trim_start_matches("gen").parse().unwrap();
        let n: i64 = c
            .query_row(
                "SELECT count(*) FROM chunks c JOIN files f USING (file_id) WHERE f.rel_path = ?1",
                [format!("f{i}.md")],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n as usize, PARAS, "file {i}");
        // The keyword index finds this file's paragraphs under its generation word only.
        let q = format!("{} {}", word(1_000_000 + g), word(2_000_000 + i));
        let hits = r.search_terms(&r.query_terms(&q), MatchMode::All, 0, 1000).unwrap();
        assert_eq!(hits.len(), PARAS, "file {i} gen {g}: keyword index disagrees with chunks");
        gens.push(g);
    }
    gens
}

#[test]
fn abort_inside_transaction_keeps_old_state() {
    let e = Env::with_options(small_cache());
    // The child registers source "/corpus"; use the same root here.
    let src = e.idx.writer().source("/corpus").unwrap();
    for i in 0..FILES {
        let (u, t) = update(src, i, 1);
        e.idx.writer().index_file(&e.idx.prepare(u, &t).unwrap()).unwrap();
    }
    let db = e.db_path();
    let status = spawn("abort", &db, 0).wait().unwrap();
    assert!(!status.success(), "child should have aborted");
    let wal = std::fs::metadata(format!("{}-wal", db.display())).map(|m| m.len()).unwrap_or(0);
    assert!(wal > 0);
    drop(e.idx);
    let gens = check_generations(&db);
    assert_eq!(gens, vec![1; FILES], "aborted transaction must leave generation 1 everywhere");
}

#[test]
fn kill_during_writes_leaves_old_or_new() {
    let e = Env::new();
    let src = e.idx.writer().source("/corpus").unwrap();
    for i in 0..FILES {
        let (u, t) = update(src, i, 1);
        e.idx.writer().index_file(&e.idx.prepare(u, &t).unwrap()).unwrap();
    }
    let db = e.db_path();
    drop(e.idx);
    let mut start = 2;
    let mut advanced = false;
    for round in 0..6u64 {
        let mut child = spawn("loop", &db, start);
        // Varying delays land the kill at different points of a transaction.
        std::thread::sleep(Duration::from_millis(150 + round * 97 % 400));
        child.kill().unwrap(); // SIGKILL on Unix
        child.wait().unwrap();
        let gens = check_generations(&db);
        let max = *gens.iter().max().unwrap();
        let min = *gens.iter().min().unwrap();
        assert!(max - min <= 1, "files more than one generation apart: {gens:?}");
        advanced |= max >= start;
        start = max + 1;
    }
    assert!(advanced, "the child never committed anything; the test proved nothing");
}
