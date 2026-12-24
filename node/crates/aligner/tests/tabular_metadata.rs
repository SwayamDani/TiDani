//! The tabular metadata the handler emits, against the cloud's pinned contract
//! (`swarm_contracts.tabular`, vectors copied to `testdata/tabular_metadata.json`).
//!
//! `check` encodes the contract's rules; it is itself checked against every valid and invalid
//! vector. The metadata under test is built by the handler's own functions from real results of
//! a real tabular store, with small tables both re-read (default) and copied (`never()`).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, missing_docs)]

use std::collections::BTreeSet;
use std::path::Path;
use std::time::Duration;

use aligner::handler::{card_metadata, sql_error_metadata, sql_max_rows, sql_result_metadata};
use serde_json::{Map, Value};
use tabular::card::CardOptions;
use tabular::sql::{QueryError, QueryOptions, StaleFile};
use tabular::store::{RereadOptions, SourceFile, Store, StoreOptions};

fn chars(s: &str) -> usize {
    s.chars().count()
}

fn string_in(v: &Value, what: &str, min: usize, max: usize) -> Result<(), String> {
    let s = v.as_str().ok_or(format!("{what}: not a string"))?;
    if (min..=max).contains(&chars(s)) {
        Ok(())
    } else {
        Err(format!("{what}: length {} outside {min}..={max}", chars(s)))
    }
}

fn table_name(v: &Value) -> Result<(), String> {
    string_in(v, "table", 1, 200)?;
    if v.as_str().unwrap().chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        Ok(())
    } else {
        Err(format!("table name {v} is not a plain identifier"))
    }
}

fn warnings(v: &Value) -> Result<(), String> {
    let a = v.as_array().ok_or("warnings: not a list")?;
    if a.len() > 8 {
        return Err(format!("{} warnings", a.len()));
    }
    a.iter().try_for_each(|w| string_in(w, "warning", 1, 240))
}

fn keys_ok(m: &Map<String, Value>, required: &[&str], optional: &[&str]) -> Result<(), String> {
    for r in required {
        if !m.contains_key(*r) {
            return Err(format!("missing {r}"));
        }
    }
    for k in m.keys() {
        if !required.contains(&k.as_str()) && !optional.contains(&k.as_str()) {
            return Err(format!("unknown field {k}"));
        }
    }
    Ok(())
}

fn cell_ok(v: &Value) -> Result<(), String> {
    match v {
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => Ok(()),
        other => Err(format!("cell {other} is not a scalar")),
    }
}

/// The contract's rules (`SchemaCardMetadata | SqlResultMetadata | SqlErrorMetadata`).
fn check(v: &Value) -> Result<(), String> {
    let m = v.as_object().ok_or("not an object")?;
    match m.get("kind").and_then(Value::as_str) {
        Some("schema_card") => {
            keys_ok(m, &["kind", "path", "table"], &["sheet", "warnings", "match"])?;
            string_in(&m["path"], "path", 1, 512)?;
            table_name(&m["table"])?;
            if let Some(s) = m.get("sheet").filter(|s| !s.is_null()) {
                string_in(s, "sheet", 0, 512)?;
            }
            match m.get("match") {
                None | Some(Value::Null) => {}
                Some(Value::String(s)) if s == "match" || s == "weak" => {}
                Some(other) => return Err(format!("match {other}")),
            }
            m.get("warnings").map_or(Ok(()), warnings)
        }
        Some("sql_result") => {
            keys_ok(m, &["kind", "columns", "rows", "total_rows", "sql_executed"], &["truncated", "tables"])?;
            let cols = m["columns"].as_array().ok_or("columns: not a list")?;
            if cols.len() > 1024 {
                return Err("too many columns".into());
            }
            cols.iter().try_for_each(|c| string_in(c, "column", 0, 512))?;
            let rows = m["rows"].as_array().ok_or("rows: not a list")?;
            if rows.len() > 200 {
                return Err(format!("{} rows", rows.len()));
            }
            for r in rows {
                r.as_array().ok_or("row: not a list")?.iter().try_for_each(cell_ok)?;
            }
            match &m["total_rows"] {
                Value::Null => {}
                n if n.as_u64().is_some() => {}
                other => return Err(format!("total_rows {other}")),
            }
            match m.get("truncated") {
                None | Some(Value::Null) => {}
                Some(Value::String(s)) if s == "rows" || s == "bytes" => {}
                Some(other) => return Err(format!("truncated {other}")),
            }
            string_in(&m["sql_executed"], "sql_executed", 1, 16_000)?;
            if let Some(t) = m.get("tables") {
                let t = t.as_array().ok_or("tables: not a list")?;
                if t.len() > 64 {
                    return Err("too many tables".into());
                }
                for p in t {
                    let p = p.as_object().ok_or("table entry: not an object")?;
                    keys_ok(p, &["table", "rel_path"], &["sheet", "warnings"])?;
                    table_name(&p["table"])?;
                    string_in(&p["rel_path"], "rel_path", 1, 512)?;
                    if let Some(s) = p.get("sheet").filter(|s| !s.is_null()) {
                        string_in(s, "sheet", 0, 512)?;
                    }
                    p.get("warnings").map_or(Ok(()), warnings)?;
                }
            }
            Ok(())
        }
        Some("sql_error") => {
            keys_ok(m, &["kind", "error", "error_kind"], &[])?;
            string_in(&m["error"], "error", 1, 2_000)?;
            match m["error_kind"].as_str() {
                Some("rejected" | "failed" | "timeout" | "stale") => Ok(()),
                other => Err(format!("error_kind {other:?}")),
            }
        }
        other => Err(format!("kind {other:?}")),
    }
}

fn vectors() -> Vec<(String, bool, Value)> {
    let text =
        std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/tabular_metadata.json")).unwrap();
    let v: Value = serde_json::from_str(&text).unwrap();
    v["cases"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| (c["name"].as_str().unwrap().to_string(), c["valid"].as_bool().unwrap(), c["metadata"].clone()))
        .collect()
}

/// The key set of a kind: the union over its valid vectors (the richest vector has them all).
fn contract_keys(kind: &str) -> BTreeSet<String> {
    let mut all = BTreeSet::new();
    for (_, valid, m) in vectors() {
        if valid && m["kind"] == kind {
            all.extend(m.as_object().unwrap().keys().cloned());
        }
    }
    all
}

fn keys_of(m: &Map<String, Value>) -> BTreeSet<String> {
    m.keys().cloned().collect()
}

#[test]
fn the_checker_agrees_with_every_vector() {
    let vs = vectors();
    assert_eq!(vs.len(), 19);
    for (name, valid, m) in &vs {
        let r = check(m);
        assert_eq!(r.is_ok(), *valid, "{name}: {r:?}");
    }
}

struct Env {
    _dir: tempfile::TempDir,
    store: Store,
    tables: Vec<(String, String, Vec<String>)>, // (rel_path, table, table names of file)
}

fn csv_of_rows(n: usize) -> String {
    let mut s = String::from("id,label\n");
    for i in 0..n {
        s.push_str(&format!("{i},label number {i}\n"));
    }
    s
}

fn env(reread: RereadOptions) -> Env {
    let dir = tempfile::tempdir().unwrap();
    let files = [
        ("totals.csv", "item,qty\napple,3\npear,4\nTotal,7\n".to_string()),
        ("dates.csv", "id,when\n1,01/02/2024\n2,03/04/2024\n3,05/06/2024\n".to_string()),
        ("big.csv", csv_of_rows(3000)),
    ];
    let store = Store::open(dir.path().join("t.duckdb"), StoreOptions { reread, ..Default::default() }).unwrap();
    let mut tables = Vec::new();
    for (rel, body) in &files {
        let p = dir.path().join(rel);
        std::fs::write(&p, body).unwrap();
        let rep = store.ingest(&SourceFile { source_id: 1, rel_path: rel, path: &p, level: 0 }).unwrap();
        assert_eq!(rep.status, tabular::store::FileStatus::Indexed, "{rel}: {rep:?}");
        tables.push((rel.to_string(), rep.tables[0].clone(), rep.tables.clone()));
    }
    Env { _dir: dir, store, tables }
}

impl Env {
    fn table(&self, rel: &str) -> &str {
        &self.tables.iter().find(|t| t.0 == rel).unwrap().1
    }
}

fn run(reread: RereadOptions) {
    let e = env(reread);
    let card_keys = contract_keys("schema_card");
    let result_keys = contract_keys("sql_result");
    let error_keys = contract_keys("sql_error");
    let mut warned_card = false;
    let mut ambiguous = false;

    // Schema cards, one per table of each file.
    for (rel, _, names) in &e.tables {
        for card in e.store.file_cards(1, rel, 0, &CardOptions::default()).unwrap() {
            assert!(names.contains(&card.table));
            let m = card_metadata(rel, &card, "match");
            assert_eq!(keys_of(&m), card_keys, "{rel}");
            let v = Value::Object(m);
            check(&v).unwrap_or_else(|er| panic!("{rel}: {er}: {v}"));
            warned_card |=
                v["warnings"].as_array().unwrap().iter().any(|w| w.as_str().unwrap().contains("total/summary"));
            ambiguous |= v["warnings"].as_array().unwrap().iter().any(|w| w.as_str().unwrap().contains("ambiguous"));
        }
    }
    assert!(warned_card, "totals row warning missing");
    assert!(ambiguous, "ambiguous date warning missing");

    let result = |sql: &str, o: &QueryOptions| -> Value {
        let r = e.store.query(sql, o).unwrap_or_else(|er| panic!("{sql}: {er}"));
        let m = sql_result_metadata(&r);
        assert_eq!(keys_of(&m), result_keys, "{sql}");
        let v = Value::Object(m);
        check(&v).unwrap_or_else(|er| panic!("{sql}: {er}: {v}"));
        v
    };
    let error = |sql: &str, o: &QueryOptions| -> Value {
        let er = e.store.query(sql, o).expect_err(sql);
        let m = sql_error_metadata(&er);
        assert_eq!(keys_of(&m), error_keys);
        let v = Value::Object(m);
        check(&v).unwrap_or_else(|x| panic!("{sql}: {x}: {v}"));
        v
    };

    // A success with provenance and a warning.
    let totals = e.table("totals.csv");
    let v = result(&format!("SELECT sum(qty) AS total FROM {totals}"), &QueryOptions::default());
    assert_eq!((v["truncated"].clone(), v["total_rows"].clone()), (Value::Null, Value::from(1)));
    assert_eq!(v["rows"], serde_json::json!([[7]]));
    let t = &v["tables"][0];
    assert_eq!((t["table"].as_str(), t["rel_path"].as_str()), (Some(totals), Some("totals.csv")));
    assert!(t["warnings"].as_array().unwrap().iter().any(|w| w.as_str().unwrap().contains("total/summary")), "{t}");

    // Rows cut by the cap `top_k` asks for.
    let big = e.table("big.csv");
    let o = QueryOptions { max_rows: sql_max_rows(2), ..Default::default() };
    let v = result(&format!("SELECT id FROM {big} ORDER BY id"), &o);
    assert_eq!(v["truncated"], "rows");
    assert_eq!(v["rows"].as_array().unwrap().len(), 2);
    assert_eq!(v["total_rows"], 3000);
    // Never more than 200 rows, whatever top_k says.
    let o = QueryOptions { max_rows: sql_max_rows(100_000), ..Default::default() };
    let v = result(&format!("SELECT id FROM {big} ORDER BY id"), &o);
    assert_eq!(v["rows"].as_array().unwrap().len(), 200);
    // Cut by bytes.
    let o = QueryOptions { max_bytes: 1000, ..Default::default() };
    assert_eq!(result(&format!("SELECT label FROM {big}"), &o)["truncated"], "bytes");

    // Rejection, failure, timeout.
    let v = error("SELECT * FROM payroll", &QueryOptions::default());
    assert_eq!(v["error_kind"], "rejected");
    let v = error(&format!("SELECT nope FROM {totals}"), &QueryOptions::default());
    assert_eq!(v["error_kind"], "failed");
    let slow = format!("SELECT count(*) FROM {big} a, {big} b, {big} c WHERE a.label || b.label < c.label");
    let v = error(&slow, &QueryOptions { timeout: Duration::from_millis(300), ..Default::default() });
    assert_eq!(v["error_kind"], "timeout");
}

#[test]
fn small_tables_re_read_at_query_time() {
    run(RereadOptions::default());
}

#[test]
fn small_tables_copied_into_the_store() {
    run(RereadOptions::never());
}

#[test]
fn stale_is_reported_as_stale() {
    let e = QueryError::Stale(vec![StaleFile { source_id: 1, rel_path: "a.csv".into() }]);
    let v = Value::Object(sql_error_metadata(&e));
    check(&v).unwrap();
    assert_eq!(v["error_kind"], "stale");
}

#[test]
fn bounds_are_applied_on_char_boundaries() {
    // Error text cut to 2000 characters, never inside a character.
    let v = Value::Object(sql_error_metadata(&QueryError::Rejected("é".repeat(3000))));
    check(&v).unwrap();
    assert_eq!(chars(v["error"].as_str().unwrap()), 2000);
    assert_eq!(v["error_kind"], "rejected");

    // A card with 12 warnings, one of them long and multi-byte: 8 kept, each at most 240.
    let mut ws: Vec<String> = (0..12).map(|i| format!("warning {i}")).collect();
    ws[0] = "日".repeat(500);
    let card = tabular::card::SchemaCard {
        table: "t_1".into(),
        source: "a.csv".into(),
        sheet: String::new(),
        title: None,
        rows: 1,
        columns: Vec::new(),
        omitted_columns: 0,
        warnings: ws,
    };
    let v = Value::Object(card_metadata("a.csv", &card, "weak"));
    check(&v).unwrap();
    let w = v["warnings"].as_array().unwrap();
    assert_eq!(w.len(), 8);
    assert_eq!(chars(w[0].as_str().unwrap()), 240);

    // Row cap of a request.
    assert_eq!(
        (
            sql_max_rows(-3),
            sql_max_rows(0),
            sql_max_rows(5),
            sql_max_rows(200),
            sql_max_rows(201),
            sql_max_rows(i64::MAX)
        ),
        (1, 1, 5, 200, 200, 200)
    );
}
