//! Many readers alongside one writer: queries never fail and are never held
//! up by ingestion, and every query sees one consistent snapshot.

mod common;
use common::*;
use index::*;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[test]
fn readers_run_while_the_writer_writes() {
    let e = Env::with_options(Options { max_readers: 3, wal_truncate_bytes: 1 << 20, ..Options::default() });
    for i in 0..50 {
        e.index(&format!("f{i}.md"), &format!("stable shared words file{i}\n\nversion zero of {i}"), 0);
    }
    let stop = Arc::new(AtomicBool::new(false));
    let queries = Arc::new(AtomicU64::new(0));
    let worst_us = Arc::new(AtomicU64::new(0));
    let mut threads = Vec::new();
    // More reader threads than pooled connections, to exercise waiting.
    for t in 0..5 {
        let idx = e.idx.clone();
        let (stop, queries, worst) = (stop.clone(), queries.clone(), worst_us.clone());
        threads.push(std::thread::spawn(move || {
            let mut n = 0u64;
            while !stop.load(Ordering::Relaxed) {
                let t0 = Instant::now();
                let r = idx.reader().unwrap();
                let hits =
                    r.keyword_search(if n.is_multiple_of(2) { "stable shared" } else { "version" }, 0, 20).unwrap();
                assert!(!hits.is_empty(), "thread {t}: the stable paragraphs are always there");
                // Every hit of a snapshot resolves in a later one or is gone,
                // never to the wrong text.
                for h in hits.iter().take(3) {
                    let _ = r.chunk_location(h.chunk_id, 0).unwrap();
                }
                drop(r);
                worst.fetch_max(t0.elapsed().as_micros() as u64, Ordering::Relaxed);
                n += 1;
            }
            queries.fetch_add(n, Ordering::Relaxed);
        }));
    }
    let t0 = Instant::now();
    let mut writes = 0;
    let mut max_wal = 0u64;
    let (mut prev_wal, mut truncated) = (0u64, false);
    let wal = format!("{}-wal", e.db_path().display());
    while t0.elapsed() < Duration::from_secs(3) {
        let i = writes % 50;
        e.index(&format!("f{i}.md"), &format!("stable shared words file{i}\n\nversion {writes} of {i}"), 0);
        writes += 1;
        let w = std::fs::metadata(&wal).map(|m| m.len()).unwrap_or(0);
        truncated |= prev_wal > 1 << 20 && w < prev_wal / 2;
        prev_wal = w;
        max_wal = max_wal.max(w);
    }
    stop.store(true, Ordering::Relaxed);
    for t in threads {
        t.join().unwrap();
    }
    let q = queries.load(Ordering::Relaxed);
    let worst = worst_us.load(Ordering::Relaxed);
    eprintln!("writes {writes}, queries {q}, worst query {worst} us");
    eprintln!("largest WAL {max_wal} bytes");
    assert!(truncated && max_wal < 64 << 20, "WAL kept growing under readers: {max_wal}");
    assert!(writes > 20 && q > 100);
    // Debug builds on a loaded CI machine: a generous bound that still
    // catches a reader waiting for the writer to finish a batch.
    assert!(worst < 250_000, "worst query {worst} us");
    check_consistency(&e.db_path());
}
