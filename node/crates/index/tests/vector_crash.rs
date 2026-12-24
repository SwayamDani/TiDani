//! Crash consistency of the vector files against the SQLite transaction.
//!
//! The parent re-runs this test binary as a child that writes and dies at a
//! chosen point: after the new records are written but before they are
//! synced, after the sync but before COMMIT, after COMMIT but before the
//! level array is updated, or at a random moment (SIGKILL). After each, the
//! index is reopened and checked against an independent model: every live
//! text's record holds its own vector, every slot's level is the lowest
//! level of its chunks, the band sums are exact, and search equals brute
//! force at every level.

mod common;
use common::vec::*;
use common::*;
use index::vectors::failpoint;
use index::*;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

const CHILD: &str = "INDEX_VECTOR_CRASH_CHILD";
const FILES: usize = 4;
const PARAS: usize = 10;

/// Paragraph `p` of file `i` at generation `g`. The first three are shared by
/// every file and recur every third generation, so texts are deduplicated
/// across files at different levels and come back after being freed.
fn para(i: usize, g: usize, p: usize) -> String {
    if p < 3 {
        format!("shared paragraph {p} of round {}", g % 3)
    } else {
        format!("file {i} generation {g} paragraph {p} with words w{}", i * 31 + g * 7 + p)
    }
}

fn level(i: usize, g: usize) -> i64 {
    ((i + g) % 4) as i64
}

fn update(src: SourceId, i: usize, g: usize) -> (FileUpdate, String) {
    let text = (0..PARAS).map(|p| para(i, g, p)).collect::<Vec<_>>().join("\n\n");
    let mut u = update_for(
        src,
        &format!("f{i}.md"),
        &text,
        FileStat { size: text.len() as u64, mtime_ns: g as i64 },
        level(i, g),
        false,
    );
    for c in &mut u.chunks {
        c.unit_ref = Some(format!("gen{g}"));
    }
    (u, text)
}

fn prepared(idx: &Index, src: SourceId, i: usize, g: usize) -> PreparedFile {
    let (u, t) = update(src, i, g);
    let mut p = idx.prepare(u, &t).unwrap();
    // Vectors for every chunk, as a caller that does not ask would supply.
    for k in 0..PARAS {
        idx.attach_vector(&mut p, k, &vec_of(&para(i, g, k))).unwrap();
    }
    p
}

fn text_of(c: &ChunkRow) -> String {
    let i: usize = c.rel_path[1..c.rel_path.len() - 3].parse().unwrap();
    let g: usize = c.unit_ref.as_deref().unwrap()[3..].parse().unwrap();
    para(i, g, c.ordinal as usize)
}

#[test]
fn vector_crash_child() {
    let Ok(spec) = std::env::var(CHILD) else {
        return;
    };
    let (mode, db) = spec.split_once(':').unwrap();
    let idx = Index::open(db, Arc::new(SimpleTokenizer), opts(true)).unwrap();
    let src = idx.writer().source("/corpus").unwrap();
    let batch = |g: usize, files: [usize; 2]| {
        let ps: Vec<PreparedFile> = files.iter().map(|&i| prepared(&idx, src, i, g)).collect();
        idx.writer()
            .transaction(|tx| {
                for p in &ps {
                    tx.index_file(p)?;
                }
                Ok(())
            })
            .unwrap();
    };
    match mode {
        "loop" => {
            let mut g: usize = std::env::var("START_GEN").unwrap().parse().unwrap();
            loop {
                batch(g, [0, 1]);
                batch(g, [2, 3]);
                g += 1;
            }
        }
        point => {
            failpoint::arm(match point {
                "records_written" => failpoint::RECORDS_WRITTEN,
                "before_commit" => failpoint::BEFORE_COMMIT,
                "after_commit" => failpoint::AFTER_COMMIT,
                _ => panic!("unknown mode"),
            });
            batch(2, [0, 1]);
            unreachable!("the failpoint should have aborted");
        }
    }
}

fn spawn(mode: &str, db: &Path, start_gen: usize) -> std::process::Child {
    Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "vector_crash_child", "--nocapture"])
        .env(CHILD, format!("{mode}:{}", db.display()))
        .env("START_GEN", start_gen.to_string())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap()
}

fn lvl_clean(db: &Path) -> bool {
    std::fs::read(format!("{}-vectors.lvl", db.display())).unwrap()[24] == 1
}

/// Reopens the index and checks everything; returns each file's generation.
fn check(db: &Path) -> Vec<usize> {
    check_consistency(db);
    let idx = Index::open(db, Arc::new(SimpleTokenizer), opts(true)).unwrap();
    let live = live_texts(db, &text_of);
    check_vectors(&idx, &live);
    assert_search_matches(&idx, &live, true, 2);
    let c = common::open_db(db);
    (0..FILES)
        .map(|i| {
            let gens: Vec<String> = c
                .prepare("SELECT DISTINCT c.unit_ref FROM chunks c JOIN files f USING (file_id) WHERE f.rel_path = ?1")
                .unwrap()
                .query_map([format!("f{i}.md")], |r| r.get(0))
                .unwrap()
                .map(|r| r.unwrap())
                .collect();
            assert_eq!(gens.len(), 1, "file {i} mixes generations {gens:?}");
            gens[0][3..].parse().unwrap()
        })
        .collect()
}

fn setup() -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("index.db");
    let idx = Index::open(&db, Arc::new(SimpleTokenizer), opts(true)).unwrap();
    let src = idx.writer().source("/corpus").unwrap();
    for i in 0..FILES {
        let p = prepared(&idx, src, i, 1);
        idx.writer().index_file(&p).unwrap();
    }
    drop(idx);
    assert!(lvl_clean(&db), "an orderly close marks the files clean");
    (dir, db)
}

fn crash_at(point: &str) -> Vec<usize> {
    let (_dir, db) = setup();
    let status = spawn(point, &db, 0).wait().unwrap();
    assert!(!status.success(), "child should have aborted at {point}");
    assert!(!lvl_clean(&db), "a crash leaves the files marked unclean");
    check(&db)
}

#[test]
fn crash_after_records_written_keeps_old_state() {
    assert_eq!(crash_at("records_written"), vec![1; FILES]);
}

#[test]
fn crash_before_commit_keeps_old_state() {
    assert_eq!(crash_at("before_commit"), vec![1; FILES]);
}

#[test]
fn crash_after_commit_rebuilds_levels() {
    // Files 0 and 1 committed generation 2 (new texts, shared texts at new
    // levels) but the level array never saw it: the reopen must rebuild it.
    assert_eq!(crash_at("after_commit"), vec![2, 2, 1, 1]);
}

#[test]
fn kill_during_vector_writes() {
    let (_dir, db) = setup();
    let mut start = 2;
    let mut advanced = 0;
    for round in 0..6u64 {
        let mut child = spawn("loop", &db, start);
        std::thread::sleep(Duration::from_millis(120 + round * 97 % 400));
        child.kill().unwrap(); // SIGKILL on Unix
        child.wait().unwrap();
        let gens = check(&db);
        let max = *gens.iter().max().unwrap();
        let min = *gens.iter().min().unwrap();
        assert!(max - min <= 1, "files more than one generation apart: {gens:?}");
        // Files go in committed pairs.
        assert_eq!(gens[0], gens[1]);
        assert_eq!(gens[2], gens[3]);
        if max >= start {
            advanced += 1;
        }
        start = max + 1;
    }
    assert!(advanced > 0, "the child never committed; the test proved nothing");
}
