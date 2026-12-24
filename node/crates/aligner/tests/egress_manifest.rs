//! The metadata keys the aligner's handler writes into `results[].metadata` for tabular
//! answers, against `node/egress-manifest.json` (RFC 0002 section 10). Built from fully
//! populated struct literals of the tabular types, so a new field there is a compile error
//! here; paths use the manifest's notation (`a[]` arrays, `a[].b` elements).
//!
//! Not covered (the metadata is built inline, not by a pub fn): text/code search results
//! (`path unit_kind unit provenance match`; the schema card's `match` is covered here) and schema mode (`kind tables`); the manifest says
//! so under `proved_by`.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, missing_docs)]

use std::collections::BTreeSet;
use std::time::Duration;

use aligner::handler::{card_metadata, sql_error_metadata, sql_result_metadata};
use serde_json::{Map, Value};
use tabular::card::SchemaCard;
use tabular::sql::{CellValue, QueryError, QueryResult, TableRef, Truncation};

const MANIFEST: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../egress-manifest.json"));

fn manifest_keys(id: &str) -> BTreeSet<String> {
    let m: Value = serde_json::from_str(MANIFEST).unwrap();
    let entry =
        m["asked"].as_array().unwrap().iter().find(|e| e["id"] == id).unwrap_or_else(|| panic!("no entry {id}"));
    entry["fields"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["path"].as_str().unwrap().strip_prefix("metadata.").expect("metadata.* paths").to_string())
        .collect()
}

fn collect(value: &Value, prefix: &str, out: &mut BTreeSet<String>) {
    let Value::Object(object) = value else { return };
    for (key, v) in object {
        let path = if prefix.is_empty() { key.clone() } else { format!("{prefix}.{key}") };
        match v {
            Value::Array(items) => {
                let p = format!("{path}[]");
                out.insert(p.clone());
                for item in items {
                    collect(item, &p, out);
                }
            }
            Value::Object(_) => {
                out.insert(path.clone());
                collect(v, &path, out);
            }
            _ => {
                out.insert(path);
            }
        }
    }
}

fn paths(metadata: Map<String, Value>) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    collect(&Value::Object(metadata), "", &mut out);
    out
}

fn table() -> TableRef {
    TableRef {
        table: "t".into(),
        source_id: 1,
        rel_path: "a.xlsx".into(),
        sheet: "S".into(),
        warnings: vec!["w".into()],
    }
}

#[test]
fn schema_card_metadata_keys_are_the_manifests() {
    let card = SchemaCard {
        table: "t".into(),
        source: "a.xlsx".into(),
        sheet: "S".into(),
        title: Some("T".into()),
        rows: 1,
        columns: Vec::new(),
        omitted_columns: 0,
        warnings: vec!["w".into()],
    };
    let expected = manifest_keys("retrieve_response_search_schema_card");
    // Both verdicts the relevance floor gives; the `match` key is always there.
    for verdict in ["match", "weak"] {
        let metadata = card_metadata("a.xlsx", &card, verdict);
        assert_eq!(metadata["match"], verdict);
        assert_eq!(paths(metadata), expected);
    }
}

#[test]
fn sql_result_metadata_keys_are_the_manifests() {
    let result = QueryResult {
        columns: vec!["c".into()],
        rows: vec![vec![CellValue::Int(1)]],
        total_rows: Some(1),
        truncated: Some(Truncation::Rows),
        sql_executed: "SELECT 1".into(),
        tables: vec![table()],
    };
    assert_eq!(paths(sql_result_metadata(&result)), manifest_keys("retrieve_response_sql_result"));
}

#[test]
fn sql_error_metadata_keys_are_the_manifests() {
    let expected = manifest_keys("retrieve_response_sql_error");
    for error in
        [QueryError::Rejected("no".into()), QueryError::Timeout(Duration::from_secs(1)), QueryError::Failed("x".into())]
    {
        assert_eq!(paths(sql_error_metadata(&error)), expected);
    }
}
