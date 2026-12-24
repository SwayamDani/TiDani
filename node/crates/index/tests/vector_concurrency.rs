//! Searches running while the writer replaces files, frees and reuses slots
//! and moves texts between levels. Every hit must carry the score of its own
//! text's vector and be visible at the caller's level.

mod common;
use common::vec::*;
use common::*;
use index::vectors::{sign_code, BitQuery};
use index::*;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

const FILES: usize = 6;
const PARAS: usize = 8;

fn para(i: usize, g: usize, p: usize) -> String {
    if p < 2 {
        format!("shared {p} round {}", g % 4)
    } else {
        format!("file {i} gen {g} para {p}")
    }
}

fn prepared(idx: &Index, src: SourceId, i: usize, g: usize) -> PreparedFile {
    let text = (0..PARAS).map(|p| para(i, g, p)).collect::<Vec<_>>().join("\n\n");
    let level = ((i + g) % 5) as i64;
    let mut u = update_for(
        src,
        &format!("f{i}.md"),
        &text,
        FileStat { size: text.len() as u64, mtime_ns: g as i64 },
        level,
        false,
    );
    for (p, c) in u.chunks.iter_mut().enumerate() {
        c.unit_ref = Some(format!("{i}/{g}/{p}"));
    }
    let mut pf = idx.prepare(u, &text).unwrap();
    for p in 0..PARAS {
        idx.attach_vector(&mut pf, p, &vec_of(&para(i, g, p))).unwrap();
    }
    pf
}

#[test]
fn searches_during_writes_never_mix_vectors() {
    let e = Env::with_options(opts(false));
    let idx = e.idx.clone();
    let src = idx.writer().source("/corpus").unwrap();
    for i in 0..FILES {
        idx.writer().index_file(&prepared(&idx, src, i, 0)).unwrap();
    }
    let stop = Arc::new(AtomicBool::new(false));
    let checked = Arc::new(AtomicUsize::new(0));
    let writer = {
        let (idx, stop) = (idx.clone(), stop.clone());
        std::thread::spawn(move || {
            let mut g = 1;
            while !stop.load(Ordering::Relaxed) {
                // Pairs in one transaction, so freed slots wait for the commit.
                for pair in [[0, 1], [2, 3], [4, 5]] {
                    let ps: Vec<_> = pair.iter().map(|&i| prepared(&idx, src, i, g)).collect();
                    idx.writer()
                        .transaction(|tx| {
                            for p in &ps {
                                tx.index_file(p)?;
                            }
                            Ok(())
                        })
                        .unwrap();
                }
                g += 1;
            }
            g
        })
    };
    let readers: Vec<_> = (0..3)
        .map(|t| {
            let (idx, stop, checked) = (idx.clone(), stop.clone(), checked.clone());
            std::thread::spawn(move || {
                let mut n = 0u64;
                while !stop.load(Ordering::Relaxed) {
                    n += 1;
                    let q = seeded_vec(t * 1_000_000 + n, DIM);
                    let level = (n % 6) as i64;
                    let bq = BitQuery::new(&q);
                    let r = idx.reader().unwrap();
                    for h in r.vector_search(&q, level, 10, 0).unwrap() {
                        // The chunk may be gone already; chunk ids are never
                        // reused, so if it is found it is the same chunk.
                        let Some(loc) = r.chunk_location(h.chunk_id, level).unwrap() else {
                            continue;
                        };
                        assert!(loc.level <= level, "hit above the caller's level");
                        let parts: Vec<usize> = loc.unit_ref.unwrap().split('/').map(|x| x.parse().unwrap()).collect();
                        let text = para(parts[0], parts[1], parts[2]);
                        let mut code = vec![0u8; DIM / 8];
                        sign_code(&vec_of(&text), &mut code);
                        assert_eq!(h.score, bq.cosine(bq.score_raw(&code)), "hit scored with another text's vector");
                        checked.fetch_add(1, Ordering::Relaxed);
                    }
                }
            })
        })
        .collect();
    std::thread::sleep(Duration::from_millis(1500));
    stop.store(true, Ordering::Relaxed);
    let gens = writer.join().unwrap();
    for r in readers {
        r.join().unwrap();
    }
    assert!(gens > 3, "the writer barely ran ({gens} generations)");
    assert!(checked.load(Ordering::Relaxed) > 100, "too few hits checked");
    let db = e.db_path();
    let live = live_texts(&db, &|c: &ChunkRow| {
        let p: Vec<usize> = c.unit_ref.as_deref().unwrap().split('/').map(|x| x.parse().unwrap()).collect();
        para(p[0], p[1], p[2])
    });
    check_vectors(&idx, &live);
    assert_search_matches(&idx, &live, false, 2);
}
