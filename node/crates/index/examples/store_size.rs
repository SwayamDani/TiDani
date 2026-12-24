//! Where a node's index bytes go (measurement only; not shipped).
//!
//! ```text
//! HOME=<node home's parent> TIDANI_HEADLESS=1 cargo run --release -p index --example store_size -- \
//!     --index-dir <home>/.swarm/aligner/index [--settle-copy DIR]
//! ```
//!
//! Opens `index.db` read-only with the node's own key (from the keystore the node used; headless:
//! the key file under `$HOME`) and prints one JSON object: every file in the index directory with
//! its size; `dbstat` per table and index (pages, payload, unused bytes in pages), grouped as
//! `SizeReport` groups them (keyword, texts, chunks, files, doc_text, term_band, other); free pages;
//! chunks, distinct texts and the bytes the chunks cover. With `--settle-copy`, the database and its
//! WAL are copied to DIR, checkpointed (TRUNCATE) and VACUUMed there, and measured again, so "as the
//! node left it" and "settled" can be compared without touching the node's files.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, missing_docs)]

use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

fn arg(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1).cloned())
}

fn open(db: &Path, flags: OpenFlags) -> Connection {
    let sel = secrets::keystore::select();
    let key = secrets::keystore::storage_key(&sel).expect("the node's storage key");
    let c = Connection::open_with_flags(db, flags).unwrap();
    c.execute_batch(&key.derive(secrets::purpose::INDEX_DB).sqlcipher_pragma()).expect("key");
    c.query_row("SELECT count(*) FROM sqlite_master", [], |r| r.get::<_, i64>(0)).expect("the key opens the index");
    c
}

fn files(dir: &Path) -> Value {
    let mut m = Map::new();
    let mut total = 0u64;
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        let md = e.metadata().unwrap();
        if md.is_file() {
            total += md.len();
            m.insert(e.file_name().to_string_lossy().into_owned(), json!(md.len()));
        }
    }
    m.insert("_total".into(), json!(total));
    Value::Object(m)
}

fn group(table: &str) -> &'static str {
    if table.starts_with("lexical") {
        "keyword"
    } else {
        match table {
            "texts" => "texts",
            "chunks" => "chunks",
            "files" => "files",
            "doc_text" => "doc_text",
            "term_band" => "term_band",
            _ => "other",
        }
    }
}

fn measure(c: &Connection) -> Value {
    let owner: BTreeMap<String, String> = c
        .prepare("SELECT name, tbl_name FROM sqlite_schema")
        .unwrap()
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        .unwrap()
        .map(|r| r.unwrap())
        .collect();
    let mut per_name = Map::new();
    let mut groups: BTreeMap<&str, i64> = BTreeMap::new();
    let mut st = c
        .prepare(
            "SELECT name, count(*), sum(pgsize), sum(payload), sum(unused) FROM dbstat GROUP BY name ORDER BY 3 DESC",
        )
        .unwrap();
    let rows: Vec<(String, i64, i64, i64, i64)> = st
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))
        .unwrap()
        .map(|r| r.unwrap())
        .collect();
    let mut live = 0i64;
    for (name, pages, bytes, payload, unused) in rows {
        let table = owner.get(&name).cloned().unwrap_or_else(|| name.clone());
        *groups.entry(group(&table)).or_default() += bytes;
        live += bytes;
        per_name.insert(
            name,
            json!({"table": table, "pages": pages, "bytes": bytes, "payload": payload, "unused": unused}),
        );
    }
    // Under SQLCipher the pragma can answer as text.
    let page: i64 = c
        .query_row("PRAGMA page_size", [], |r| {
            Ok(match r.get_ref(0)? {
                rusqlite::types::ValueRef::Integer(i) => i,
                rusqlite::types::ValueRef::Text(t) => {
                    std::str::from_utf8(t).ok().and_then(|s| s.trim().parse().ok()).unwrap_or(4096)
                }
                _ => 4096,
            })
        })
        .unwrap();
    let count: i64 = c.query_row("PRAGMA page_count", [], |r| r.get(0)).unwrap();
    let free: i64 = c.query_row("PRAGMA freelist_count", [], |r| r.get(0)).unwrap();
    let (chunks, covered): (i64, Option<i64>) =
        c.query_row("SELECT count(*), sum(end - start) FROM chunks", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
    let texts: i64 = c.query_row("SELECT count(*) FROM texts", [], |r| r.get(0)).unwrap();
    json!({
        "page_size": page, "page_count": count, "free_pages": free, "free_bytes": free * page,
        "live_bytes": live, "groups": groups, "per_name": per_name,
        "chunks": chunks, "texts": texts, "covered_text_bytes": covered.unwrap_or(0),
    })
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let dir = PathBuf::from(arg(&args, "--index-dir").expect("--index-dir"));
    let db = dir.join("index.db");
    let mut out = Map::new();
    out.insert("files_as_left".into(), files(&dir));
    {
        let c = open(&db, OpenFlags::SQLITE_OPEN_READ_ONLY);
        out.insert("db_as_left".into(), measure(&c));
    }
    if let Some(copy) = arg(&args, "--settle-copy") {
        let copy = PathBuf::from(copy);
        std::fs::create_dir_all(&copy).unwrap();
        for e in std::fs::read_dir(&dir).unwrap().flatten() {
            if e.metadata().unwrap().is_file() {
                std::fs::copy(e.path(), copy.join(e.file_name())).unwrap();
            }
        }
        let c = open(&copy.join("index.db"), OpenFlags::SQLITE_OPEN_READ_WRITE);
        c.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(())).unwrap();
        c.execute_batch("VACUUM;").unwrap();
        c.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(())).unwrap();
        out.insert("db_settled".into(), measure(&c));
        drop(c);
        out.insert("files_settled".into(), files(&copy));
    }
    println!("{}", Value::Object(out));
}
