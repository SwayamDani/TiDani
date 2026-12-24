//! At-rest encryption: with a key, no file under the store directory holds a recognisable
//! piece of the data, before or after a checkpoint, and a key that does not match is a typed error.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, missing_docs)]

use std::path::{Path, PathBuf};

use secrets::StoreKey;
use tabular::error::KeyProblem;
use tabular::sql::{CellValue, QueryOptions};
use tabular::store::{FileStatus, Placement, SourceFile, Store, StoreOptions};
use tabular::Error;

const MARKER: &str = "ZEBRAQUARTZ-4421";

fn key(n: u8) -> StoreKey {
    StoreKey::from_bytes([n; 32])
}

fn opts(k: Option<StoreKey>) -> StoreOptions {
    StoreOptions { key: k, ..Default::default() }
}

struct Env {
    dir: tempfile::TempDir,
    files: PathBuf,
}

impl Env {
    fn new() -> Env {
        let dir = tempfile::tempdir().unwrap();
        let files = dir.path().join("files");
        std::fs::create_dir_all(&files).unwrap();
        // The marker is in the source files' names, and so in the paths the store records.
        std::fs::write(files.join(format!("{MARKER}-small.csv")), small_csv()).unwrap();
        std::fs::write(files.join(format!("{MARKER}-big.csv")), big_csv()).unwrap();
        Env { dir, files }
    }

    /// The store directory: the store's own files, none of the sources.
    fn store_dir(&self) -> PathBuf {
        let d = self.dir.path().join("store");
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn path(&self) -> PathBuf {
        self.store_dir().join("tabular.duckdb")
    }

    fn ingest(&self, store: &Store, name: &str, id: i64) -> Vec<String> {
        let rel = format!("{MARKER}-{name}.csv");
        let p = self.files.join(&rel);
        let r = store.ingest(&SourceFile { source_id: id, rel_path: &rel, path: &p, level: 0 }).unwrap();
        assert_eq!(r.status, FileStatus::Indexed, "{rel}: {r:?}");
        r.tables
    }
}

fn small_csv() -> String {
    let mut s = format!("id,note,{MARKER} amount\n");
    for i in 0..40 {
        s.push_str(&format!("{i},{MARKER} small row {i},{}\n", i * 3));
    }
    s
}

/// More than the re-read ceiling (20,000 rows), so it is copied into DuckDB.
fn big_csv() -> String {
    let mut s = format!("id,note,{MARKER} amount\n");
    for i in 0..25_000 {
        s.push_str(&format!("{i},{MARKER} big row {i},{}\n", i * 7 % 1000));
    }
    s
}

fn variants() -> Vec<(String, Vec<u8>)> {
    let mut out = Vec::new();
    for base in [
        MARKER.to_string(),
        MARKER.to_lowercase(),
        MARKER.replace('-', "_"),
        MARKER.to_lowercase().replace('-', "_"),
        "ZEBRAQUARTZ".into(),
    ] {
        out.push((format!("{base} (utf8)"), base.clone().into_bytes()));
        out.push((format!("{base} (utf16le)"), base.encode_utf16().flat_map(|u| u.to_le_bytes()).collect()));
    }
    out
}

fn all_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for e in std::fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        if p.is_dir() {
            all_files(&p, out);
        } else {
            out.push(p);
        }
    }
}

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

/// Every file under `dir` as raw bytes: none holds any variant of the marker. Returns the
/// files seen, so a test can check that the interesting ones existed.
fn assert_no_plaintext(dir: &Path) -> Vec<String> {
    let mut files = Vec::new();
    all_files(dir, &mut files);
    let mut names = Vec::new();
    for f in &files {
        let bytes = std::fs::read(f).unwrap();
        names.push(f.file_name().unwrap().to_string_lossy().into_owned());
        for (label, v) in variants() {
            assert!(!contains(&bytes, &v), "{} holds {label}", f.display());
        }
    }
    names
}

fn count_marker_rows(store: &Store, t: &str) -> i64 {
    let r = store
        .query(&format!("SELECT count(*) FROM {t} WHERE note LIKE '%{MARKER}%'"), &QueryOptions::default())
        .unwrap();
    match &r.rows[0][0] {
        CellValue::Int(n) => *n,
        v => panic!("{v:?}"),
    }
}

/// A control: without a key the same data is found in the files, so the scan can see it.
#[test]
fn the_scan_finds_the_marker_in_a_plaintext_store() {
    let env = Env::new();
    let path = env.path();
    let store = Store::open(&path, opts(None)).unwrap();
    env.ingest(&store, "small", 1);
    env.ingest(&store, "big", 2);
    store.checkpoint().unwrap();
    drop(store);
    let mut files = Vec::new();
    all_files(&env.store_dir(), &mut files);
    let found = |name: &str| {
        files
            .iter()
            .filter(|f| f.to_string_lossy().ends_with(name))
            .any(|f| contains(&std::fs::read(f).unwrap(), MARKER.as_bytes()))
    };
    assert!(found("tabular.duckdb"), "the DuckDB file");
    assert!(found("tabular.registry.sqlite"), "the registry");
}

#[test]
fn an_encrypted_store_holds_no_plaintext_before_or_after_a_checkpoint() {
    let env = Env::new();
    let path = env.path();
    let store = Store::open(&path, opts(Some(key(7)))).unwrap();
    let small = env.ingest(&store, "small", 1);
    let big = env.ingest(&store, "big", 2);
    let tables = store.tables(0).unwrap();
    assert!(tables.iter().any(|t| t.placement == Placement::Reread), "small file is re-read");
    assert!(tables.iter().any(|t| t.placement != Placement::Reread), "big file is in DuckDB");

    // Before a checkpoint: the write-ahead log may hold the rows.
    let names = assert_no_plaintext(&env.store_dir());
    assert!(names.iter().any(|n| n.ends_with(".duckdb")), "{names:?}");
    assert!(names.iter().any(|n| n.contains("registry")), "{names:?}");

    // Queries with the key return the rows.
    assert_eq!(count_marker_rows(&store, &big[0]), 25_000);
    assert_eq!(count_marker_rows(&store, &small[0]), 40);

    store.checkpoint().unwrap();
    assert_no_plaintext(&env.store_dir());
    assert_eq!(count_marker_rows(&store, &big[0]), 25_000);
    drop(store);
    assert_no_plaintext(&env.store_dir());

    // Reopened with the same key: the data and the registry are all there.
    let store = Store::open(&path, opts(Some(key(7)))).unwrap();
    assert_eq!(count_marker_rows(&store, &big[0]), 25_000);
    assert_eq!(count_marker_rows(&store, &small[0]), 40);
    assert_eq!(store.files().unwrap().len(), 2);
    // A write after reopening leaves the log as unreadable as the file.
    store.remove(2, &format!("{MARKER}-big.csv")).unwrap();
    env.ingest(&store, "big", 2);
    assert_no_plaintext(&env.store_dir());
}

/// The write-ahead log of an encrypted DuckDB file whose process ended before a checkpoint is
/// encrypted too. A `Store` always closes its instance (and so checkpoints) before an ingest
/// returns, so this goes to DuckDB with the options the store uses: a child process writes in a
/// transaction-per-statement session and exits without closing anything, leaving a `.wal`.
#[test]
fn a_wal_left_by_a_crash_is_encrypted() {
    const FILE: &str = "crash.duckdb";
    let hex = key(7).derive(secrets::purpose::TABULAR_DUCKDB).hex();
    if let Ok(dir) = std::env::var("AT_REST_DIR") {
        let c = duckdb::Connection::open_in_memory().unwrap();
        c.execute_batch("SET force_mbedtls_unsafe = 'true'").unwrap();
        c.execute_batch(&format!(
            "ATTACH '{dir}/{FILE}' AS s (ENCRYPTION_KEY '{}', BLOCK_SIZE 65536); USE s;",
            hex.as_str()
        ))
        .unwrap();
        c.execute_batch(&format!("CREATE TABLE t (a VARCHAR, \"{MARKER}_col\" INT)")).unwrap();
        c.execute_batch(&format!("INSERT INTO t SELECT '{MARKER} ' || i, i FROM range(5000) r(i)")).unwrap();
        // No checkpoint, no close: the process ends here.
        std::process::exit(0);
    }
    let dir = tempfile::tempdir().unwrap();
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["a_wal_left_by_a_crash_is_encrypted", "--exact", "--nocapture"])
        .env("AT_REST_DIR", dir.path())
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let names = assert_no_plaintext(dir.path());
    assert!(names.iter().any(|n| n.ends_with(".wal")), "the crash left a log to inspect: {names:?}");
    // The log replays with the key.
    let c = duckdb::Connection::open_in_memory().unwrap();
    c.execute_batch("SET force_mbedtls_unsafe = 'true'").unwrap();
    c.execute_batch(&format!("ATTACH '{}/{FILE}' AS s (ENCRYPTION_KEY '{}')", dir.path().display(), hex.as_str()))
        .unwrap();
    let n: i64 = c.query_row("SELECT count(*) FROM s.t", [], |r| r.get(0)).unwrap();
    assert_eq!(n, 5000);
}

#[test]
fn a_wrong_missing_or_surplus_key_is_a_typed_error() {
    let env = Env::new();
    let path = env.path();
    let store = Store::open(&path, opts(Some(key(7)))).unwrap();
    env.ingest(&store, "small", 1);
    env.ingest(&store, "big", 2);
    drop(store);
    let problem = |r: Result<Store, Error>| match r {
        Err(Error::Key(p)) => p,
        Err(e) => panic!("not a key error: {e}"),
        Ok(_) => panic!("opened"),
    };
    assert_eq!(problem(Store::open(&path, opts(Some(key(8))))), KeyProblem::WrongKey);
    assert_eq!(problem(Store::open(&path, opts(None))), KeyProblem::KeyRequired);
    // Nothing a failed open said holds a key.
    for k in [Some(key(8)), None] {
        let msg = Store::open(&path, opts(k)).err().unwrap().to_string();
        assert!(!msg.contains(&"08".repeat(8)) && !msg.to_lowercase().contains("attach"), "{msg}");
    }

    // A plaintext store opened with a key.
    let env = Env::new();
    let path = env.path();
    let store = Store::open(&path, opts(None)).unwrap();
    env.ingest(&store, "small", 1);
    env.ingest(&store, "big", 2);
    drop(store);
    assert_eq!(problem(Store::open(&path, opts(Some(key(7))))), KeyProblem::NotEncrypted);

    // A plaintext registry alone (only small files) opened with a key.
    let env = Env::new();
    let path = env.path();
    let store = Store::open(&path, opts(None)).unwrap();
    env.ingest(&store, "small", 1);
    drop(store);
    assert!(!path.exists());
    assert_eq!(problem(Store::open(&path, opts(Some(key(7))))), KeyProblem::NotEncrypted);

    // An encrypted registry alone, opened with the wrong key and with none.
    let env = Env::new();
    let path = env.path();
    let store = Store::open(&path, opts(Some(key(7)))).unwrap();
    env.ingest(&store, "small", 1);
    drop(store);
    assert!(!path.exists());
    assert_eq!(problem(Store::open(&path, opts(Some(key(8))))), KeyProblem::WrongKey);
    assert_eq!(problem(Store::open(&path, opts(None))), KeyProblem::KeyRequired);
}

/// The query boundary holds on the encrypted store's instances.
#[test]
fn the_query_instances_stay_locked_down_with_a_key() {
    let env = Env::new();
    let store = Store::open(env.path(), opts(Some(key(7)))).unwrap();
    let small = env.ingest(&store, "small", 1);
    let big = env.ingest(&store, "big", 2);
    let o = QueryOptions::default();
    // Stored and re-read tables in one statement: the per-query instance attaches the encrypted file.
    let r = store.query(&format!("SELECT count(*) FROM {} a, {} b WHERE a.id = b.id", big[0], small[0]), &o).unwrap();
    assert_eq!(r.rows[0][0], CellValue::Int(40));
    let outside = env.dir.path().join("secret.csv");
    std::fs::write(&outside, "a\n1\n").unwrap();
    for sql in [
        format!("SELECT * FROM read_csv('{}')", outside.display()),
        format!("SELECT * FROM '{}'", outside.display()),
        "SELECT * FROM duckdb_settings()".to_string(),
        "SELECT * FROM main._tabular_meta".to_string(),
        format!("SELECT getenv('HOME') FROM {}", big[0]),
        format!("SELECT * FROM {}; DROP TABLE {}", big[0], big[0]),
        format!("DROP TABLE {}", big[0]),
        "ATTACH 'x.db' AS y".to_string(),
        "SET enable_external_access = true".to_string(),
    ] {
        assert!(store.query(&sql, &o).is_err(), "ran: {sql}");
    }
    assert_eq!(count_marker_rows(&store, &big[0]), 25_000);
    // And the raw engine layer, on the shared reader and the per-query instance.
    store.query(&format!("SELECT 1 FROM {} LIMIT 1", big[0]), &o).unwrap();
}
