//! `Writer::settle` returns the write-ahead log to zero bytes on demand.

mod common;
use common::*;
use std::time::{Duration, Instant};

fn wal_len(e: &Env) -> u64 {
    let mut p = e.db_path().into_os_string();
    p.push("-wal");
    std::fs::metadata(p).map(|m| m.len()).unwrap_or(0)
}

fn fill(e: &Env, n: usize) {
    for i in 0..n {
        let text = (0..6)
            .map(|p| format!("settle paragraph {p} of file {i} with some words {}", i * 7 + p))
            .collect::<Vec<_>>()
            .join("\n\n");
        e.index(&format!("f{i}.md"), &text, 0);
    }
}

#[test]
fn settle_truncates_a_grown_wal() {
    let e = Env::new();
    fill(&e, 150);
    let before = wal_len(&e);
    eprintln!("wal before settle: {before} bytes");
    assert!(before > 300_000, "the log stays large after writes: {before}");
    assert!(e.idx.writer().settle().unwrap());
    assert_eq!(wal_len(&e), 0);
    assert_eq!(e.search("settle", 0).len(), 10);
}

#[test]
fn settle_with_a_reader_held_is_bounded() {
    let e = Env::new();
    fill(&e, 20);
    let r = e.idx.reader().unwrap();
    let _ = r.keyword_search("settle", 0, 5).unwrap();
    let t = Instant::now();
    let done = e.idx.writer().settle().unwrap();
    assert!(t.elapsed() < Duration::from_secs(1), "{:?}", t.elapsed());
    eprintln!("settled with a reader held: {done}");
    drop(r);
    assert!(e.idx.writer().settle().unwrap());
    assert_eq!(wal_len(&e), 0);
}
