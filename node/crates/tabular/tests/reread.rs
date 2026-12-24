//! Small files kept as decisions and re-read at query time: no DuckDB file
//! until a large table exists, verification against the saved identity,
//! stale files refused, joins with stored tables, per-query caps and the
//! cache of materialised files.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, missing_docs)]

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use tabular::sql::{CellValue, QueryError, QueryOptions, StaleFile};
use tabular::store::{FileStatus, Placement, RereadOptions, SourceFile, Store, StoreOptions};

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/fixtures")
}

struct Env {
    dir: tempfile::TempDir,
    root: PathBuf,
    store: Store,
}

fn env_with(reread: RereadOptions) -> Env {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("files");
    std::fs::create_dir_all(&root).unwrap();
    let store = Store::open(dir.path().join("t.duckdb"), StoreOptions { reread, ..Default::default() }).unwrap();
    Env { dir, root, store }
}

impl Env {
    fn write(&self, rel: &str, bytes: &[u8]) -> PathBuf {
        let p = self.root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, bytes).unwrap();
        p
    }

    fn ingest(&self, rel: &str, level: i64) -> Vec<String> {
        let p = self.root.join(rel);
        let rep = self.store.ingest(&SourceFile { source_id: 1, rel_path: rel, path: &p, level }).unwrap();
        assert_eq!(rep.status, FileStatus::Indexed, "{rel}: {rep:?}");
        rep.tables
    }

    fn q(&self, sql: &str) -> Result<Vec<Vec<CellValue>>, QueryError> {
        self.store.query(sql, &QueryOptions::default()).map(|r| r.rows)
    }
}

fn int(i: i64) -> CellValue {
    CellValue::Int(i)
}

fn set_mtime(p: &Path, t: std::time::SystemTime) {
    std::fs::OpenOptions::new().write(true).open(p).unwrap().set_modified(t).unwrap();
}

#[test]
fn ingest_copied_keeps_the_rows_when_the_file_is_deleted() {
    let e = env_with(RereadOptions::default());
    let p = e.write("d.csv", b"k,v\nx,1\ny,2\n");
    let rep = e.store.ingest_copied(&SourceFile { source_id: 1, rel_path: "d.csv", path: &p, level: 0 }).unwrap();
    assert_eq!(rep.status, FileStatus::Indexed, "{rep:?}");
    let t = rep.tables[0].clone();
    assert_eq!(e.store.table(&t, 0).unwrap().unwrap().placement, Placement::Copied);
    std::fs::remove_file(&p).unwrap();
    assert_eq!(e.q(&format!("SELECT sum(v) FROM {t}")).unwrap(), vec![vec![int(3)]]);
}

#[test]
fn small_files_never_create_the_duckdb_file() {
    let e = env_with(RereadOptions::default());
    e.write("a.csv", b"k,v\nx,1\ny,2\n");
    std::fs::copy(fixtures().join("stacked.xlsx"), e.root.join("stacked.xlsx")).unwrap();
    e.write(
        "s.json",
        br#"[{"service": "a", "port": 1, "day": "2031-01-02"}, {"service": "b", "port": 2, "day": null}]"#,
    );
    let a = e.ingest("a.csv", 0);
    let x = e.ingest("stacked.xlsx", 0);
    let j = e.ingest("s.json", 0);
    assert!(!e.store.path().exists(), "no DuckDB file for small tables");
    assert!(e.store.registry_path().exists());
    for t in a.iter().chain(&x).chain(&j) {
        assert_eq!(e.store.table(t, 0).unwrap().unwrap().placement, Placement::Reread, "{t}");
    }
    assert_eq!(e.q(&format!("SELECT sum(v) FROM {}", a[0])).unwrap(), vec![vec![int(3)]]);
    assert_eq!(e.q(&format!("SELECT sum(qty), count(*) FROM {}", x[0])).unwrap(), vec![vec![int(425), int(3)]]);
    let info = e.store.table(&j[0], 0).unwrap().unwrap();
    let types: Vec<&str> = info.columns.iter().map(|c| c.sql_type.as_str()).collect();
    assert_eq!(types, ["VARCHAR", "BIGINT", "DATE"]);
    assert_eq!(
        e.q(&format!("SELECT service, _row FROM {} WHERE port = 2", j[0])).unwrap(),
        vec![vec![CellValue::Text("b".into()), int(2)]]
    );
    assert_eq!(
        e.q(&format!("SELECT max(day) FROM {}", j[0])).unwrap(),
        vec![vec![CellValue::Text("2031-01-02".into())]]
    );
    // Cards come from the saved statistics.
    assert_eq!(info.row_count, 2);
    assert!(e.store.size_bytes() < 64 << 10, "{}", e.store.size_bytes());
    // Nested JSON is copied as before (and creates the DuckDB file).
    e.write("n.json", br#"[{"a": {"b": 1}}]"#);
    let n = e.ingest("n.json", 0);
    assert_eq!(e.store.table(&n[0], 0).unwrap().unwrap().placement, Placement::Copied);
    assert!(e.store.path().exists());
}

#[test]
fn a_changed_file_is_not_answered_from_stale_decisions() {
    let e = env_with(RereadOptions::default());
    let p = e.write("t.csv", b"k,v\nx,1\ny,2\n");
    let t = e.ingest("t.csv", 0).remove(0);
    let sql = format!("SELECT sum(v) FROM {t}");
    assert_eq!(e.q(&sql).unwrap(), vec![vec![int(3)]]);
    let mtime = std::fs::metadata(&p).unwrap().modified().unwrap();
    let stale = || vec![StaleFile { source_id: 1, rel_path: "t.csv".into() }];

    // Same size, other bytes, original mtime restored: only the hash can tell.
    // (A fresh store, so no cached copy answers first.)
    std::fs::write(&p, b"k,v\nx,7\ny,2\n").unwrap();
    set_mtime(&p, mtime);
    let fresh = Store::open(e.dir.path().join("t.duckdb"), StoreOptions::default()).unwrap();
    assert_eq!(fresh.query(&sql, &QueryOptions::default()), Err(QueryError::Stale(stale())));
    // The open store's cache does not outlive a stat change either.
    set_mtime(&p, mtime + Duration::from_secs(5));
    assert_eq!(e.q(&sql), Err(QueryError::Stale(stale())));
    // Gone.
    std::fs::remove_file(&p).unwrap();
    assert_eq!(e.q(&sql), Err(QueryError::Stale(stale())));
    // Re-indexed: answered from the new content.
    e.write("t.csv", b"k,v\nx,7\ny,2\n");
    e.ingest("t.csv", 0);
    assert_eq!(e.q(&sql).unwrap(), vec![vec![int(9)]]);
    // A refused statement reads nothing and reports nothing stale.
    std::fs::remove_file(&p).unwrap();
    assert!(matches!(e.q(&format!("SELECT getenv('HOME') FROM {t}")), Err(QueryError::Rejected(_))));
}

#[test]
fn stored_and_reread_tables_join_and_carry_their_provenance() {
    // 40-byte threshold: the small file is re-read, the other is copied.
    let e = env_with(RereadOptions { max_file_bytes: 40, ..Default::default() });
    e.write("small.csv", b"region,target\nNorth,10\nSouth,20\n");
    let mut big = String::from("region,units\n");
    for i in 0..20 {
        big.push_str(&format!("{},{}\n", if i % 2 == 0 { "North" } else { "South" }, i));
    }
    big.push_str("Total,190\n");
    e.write("big.csv", big.as_bytes());
    let s = e.ingest("small.csv", 0).remove(0);
    let b = e.ingest("big.csv", 0).remove(0);
    assert_eq!(e.store.table(&s, 0).unwrap().unwrap().placement, Placement::Reread);
    assert_eq!(e.store.table(&b, 0).unwrap().unwrap().placement, Placement::Copied);
    let r = e
        .store
        .query(
            &format!("SELECT s.region, sum(b.units) AS units, max(s.target) AS target FROM {b} b JOIN {s} s ON s.region = b.region GROUP BY s.region ORDER BY s.region"),
            &QueryOptions::default(),
        )
        .unwrap();
    assert_eq!(
        r.rows,
        vec![
            vec![CellValue::Text("North".into()), int(90), int(10)],
            vec![CellValue::Text("South".into()), int(100), int(20)]
        ]
    );
    let paths: Vec<&str> = r.tables.iter().map(|t| t.rel_path.as_str()).collect();
    assert_eq!(paths, ["big.csv", "small.csv"]);
    let big_ref = r.tables.iter().find(|t| t.rel_path == "big.csv").unwrap();
    assert!(big_ref.warnings.iter().any(|w| w.contains("total/summary")), "{:?}", big_ref.warnings);
    // A file that grows past the threshold moves to the store, and back.
    e.write("small.csv", big.as_bytes());
    e.ingest("small.csv", 0);
    assert_eq!(e.store.table(&s, 0).unwrap().unwrap().placement, Placement::Copied);
    e.write("small.csv", b"region,target\nNorth,10\n");
    e.ingest("small.csv", 0);
    assert_eq!(e.store.table(&s, 0).unwrap().unwrap().placement, Placement::Reread);
    assert_eq!(e.store.files().unwrap().len(), 2);
    assert_eq!(e.q(&format!("SELECT count(*) FROM {s}")).unwrap(), vec![vec![int(1)]]);
}

#[test]
fn per_query_caps_and_the_cache() {
    let e =
        env_with(RereadOptions { per_query_files: 1, per_query_bytes: 1 << 20, cache_files: 1, ..Default::default() });
    e.write("a.csv", b"k,v\nx,1\n");
    e.write("b.csv", b"k,w\nx,2\n");
    let a = e.ingest("a.csv", 0).remove(0);
    let b = e.ingest("b.csv", 0).remove(0);
    assert_eq!(e.store.cache_stats().0, 0);
    match e.q(&format!("SELECT * FROM {a} JOIN {b} USING (k)")) {
        Err(QueryError::Rejected(m)) => assert!(m.contains("at most 1"), "{m}"),
        other => panic!("{other:?}"),
    }
    e.q(&format!("SELECT * FROM {a}")).unwrap();
    assert_eq!(e.store.cache_stats().0, 1);
    e.q(&format!("SELECT * FROM {b}")).unwrap();
    assert_eq!(e.store.cache_stats().0, 1, "one file at most");
    // Bytes cap.
    let e = env_with(RereadOptions { max_file_bytes: 10, per_query_bytes: 10, ..Default::default() });
    e.write("a.csv", b"k\n1\n");
    e.write("b.csv", b"k\n2\n3\n4\n");
    let a = e.ingest("a.csv", 0).remove(0);
    let b = e.ingest("b.csv", 0).remove(0);
    assert!(matches!(e.q(&format!("SELECT * FROM {a}, {b}")), Err(QueryError::Rejected(_))));
    assert_eq!(e.q(&format!("SELECT k FROM {b} ORDER BY k")).unwrap(), vec![vec![int(2)], vec![int(3)], vec![int(4)]]);
    // A cache ceiling below a file keeps nothing.
    let e = env_with(RereadOptions { cache_bytes: 10, ..Default::default() });
    e.write("a.csv", b"k,v\nx,1\n");
    let a = e.ingest("a.csv", 0).remove(0);
    e.q(&format!("SELECT * FROM {a}")).unwrap();
    assert_eq!(e.store.cache_stats(), (0, 0));
}

/// Query latency for a small sheet read from disk (cold: fresh store, so the
/// cache is empty) and from the cache (warm). Run with `--ignored --nocapture`;
/// the README's numbers come from here (debug build unless stated).
#[test]
#[ignore]
fn reread_latency_cold_and_warm() {
    for rows in [20u64, 1_000, 10_000] {
        let e = env_with(RereadOptions::default());
        let mut csv = String::from("id,region,amount,day\n");
        for i in 0..rows {
            csv.push_str(&format!(
                "ID-{i:05},{},{}.25,2031-01-{:02}\n",
                ["EMEA", "APAC", "AMER"][(i % 3) as usize],
                i % 997,
                1 + i % 28
            ));
        }
        e.write("s.csv", csv.as_bytes());
        let t = e.ingest("s.csv", 0).remove(0);
        let sql = format!("SELECT region, sum(amount) FROM {t} GROUP BY region");
        let mut cold = Vec::new();
        for _ in 0..5 {
            let fresh = Store::open(e.dir.path().join("t.duckdb"), StoreOptions::default()).unwrap();
            let s = Instant::now();
            fresh.query(&sql, &QueryOptions::default()).unwrap();
            cold.push(s.elapsed());
        }
        let mut warm = Vec::new();
        e.store.query(&sql, &QueryOptions::default()).unwrap();
        for _ in 0..5 {
            let s = Instant::now();
            e.store.query(&sql, &QueryOptions::default()).unwrap();
            warm.push(s.elapsed());
        }
        cold.sort();
        warm.sort();
        println!(
            "{rows:>6} rows, {:>7} B: cold median {:?}, warm median {:?}, cache {} B",
            csv.len(),
            cold[2],
            warm[2],
            e.store.cache_stats().1
        );
    }
}
