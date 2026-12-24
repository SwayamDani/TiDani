//! Execution of validated SQL on the store's read-only instance.
//!
//! Layers, in order: [`super::validate`] on sqlparser's AST; a LIMIT of
//! `max_rows + 1` written into the AST; a second check on DuckDB's own parse
//! of the rendered statement (`json_serialize_sql`, which parses without
//! running); execution on a connection of a read-only DuckDB instance with
//! external access, extension autoloading and spilling off, memory and
//! threads limited and the configuration locked; a watchdog that interrupts
//! the statement at the deadline; row and byte caps while fetching.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use duckdb::types::{TimeUnit, ValueRef};
use duckdb::Connection;
use serde::Serialize;
use sqlparser::ast::{Expr, LimitClause, Query, Value};

use super::validate::{function_allowed, plain_identifier, validate, Rejection};
use crate::lex::civil_from_days;
use crate::read::{self, Format};
use crate::registry::SmallFile;
use crate::reread::{self, MatFile};
use crate::store::{Placement, Store, TableInfo};
use std::sync::Arc;

/// Caps for one query.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QueryOptions {
    /// Clearance level score of the caller; tables above it do not exist for the query.
    pub max_level: i64,
    /// Most rows returned.
    pub max_rows: usize,
    /// Most bytes of cell values returned.
    pub max_bytes: usize,
    /// Statement deadline (the count of a truncated result shares it).
    pub timeout: Duration,
    /// When the row cap cuts the result, count the full result (one more statement).
    pub count_total: bool,
}

impl Default for QueryOptions {
    fn default() -> Self {
        QueryOptions {
            max_level: 0,
            max_rows: 200,
            max_bytes: 256 << 10,
            timeout: Duration::from_secs(10),
            count_total: true,
        }
    }
}

/// A returned cell.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
pub enum CellValue {
    /// NULL.
    Null,
    /// Boolean.
    Bool(bool),
    /// Integer.
    Int(i64),
    /// Float.
    Float(f64),
    /// Text, and dates, times, decimals too wide for `Int`, nested values, as text.
    Text(String),
}

impl CellValue {
    fn bytes(&self) -> usize {
        match self {
            CellValue::Text(s) => s.len() + 2,
            _ => 8,
        }
    }
}

/// Why a result is shorter than the query's full result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Truncation {
    /// The row cap.
    Rows,
    /// The byte cap.
    Bytes,
}

/// Where the rows came from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TableRef {
    /// Table name.
    pub table: String,
    /// Watch source.
    pub source_id: i64,
    /// File, relative to its source.
    pub rel_path: String,
    /// Sheet.
    pub sheet: String,
    /// The table's warnings, so answers built on it can be flagged.
    pub warnings: Vec<String>,
}

/// A query's result.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct QueryResult {
    /// Column names.
    pub columns: Vec<String>,
    /// Rows.
    pub rows: Vec<Vec<CellValue>>,
    /// Rows in the full result, when known (always when not truncated).
    pub total_rows: Option<u64>,
    /// Set when rows were cut.
    pub truncated: Option<Truncation>,
    /// The statement run (rendered from the validated AST, with the cap's LIMIT).
    pub sql_executed: String,
    /// Tables read, with provenance and warnings.
    pub tables: Vec<TableRef>,
}

/// Why a query produced no result.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum QueryError {
    /// Refused by validation; nothing ran.
    #[error("refused: {0}")]
    Rejected(String),
    /// Interrupted at the deadline.
    #[error("the query ran past its {0:?} limit")]
    Timeout(Duration),
    /// DuckDB reported an error (bad column name, type mismatch, memory limit).
    #[error("query failed: {0}")]
    Failed(String),
    /// A re-read file no longer matches what was indexed. Nothing ran; the
    /// caller queues the files for re-indexing.
    #[error("not answered: {} changed since it was indexed and must be indexed again", stale_names(.0))]
    Stale(Vec<StaleFile>),
}

/// A file a query found changed since it was indexed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StaleFile {
    /// Watch source.
    pub source_id: i64,
    /// Path relative to the source.
    pub rel_path: String,
}

fn stale_names(f: &[StaleFile]) -> String {
    f.iter().map(|f| f.rel_path.as_str()).collect::<Vec<_>>().join(", ")
}

impl From<Rejection> for QueryError {
    fn from(r: Rejection) -> Self {
        QueryError::Rejected(r.0)
    }
}

impl From<crate::Error> for QueryError {
    fn from(e: crate::Error) -> Self {
        QueryError::Failed(e.to_string())
    }
}

/// Set the query's LIMIT to at most `cap`; refuse a LIMIT that is not a plain number.
fn cap_limit(q: &mut Query, cap: u64) -> Result<(), QueryError> {
    let lit = |n: u64| Expr::value(Value::Number(n.to_string(), false));
    match &mut q.limit_clause {
        None => {
            q.limit_clause =
                Some(LimitClause::LimitOffset { limit: Some(lit(cap)), offset: None, limit_by: Vec::new() });
        }
        Some(LimitClause::LimitOffset { limit, .. }) => match limit {
            None => *limit = Some(lit(cap)),
            Some(Expr::Value(v)) => match &v.value {
                Value::Number(n, _) => {
                    let given: u64 =
                        n.parse().map_err(|_| QueryError::Rejected("LIMIT must be a whole number".into()))?;
                    *limit = Some(lit(given.min(cap)));
                }
                Value::Null => *limit = Some(lit(cap)),
                _ => return Err(QueryError::Rejected("LIMIT must be a whole number".into())),
            },
            Some(_) => return Err(QueryError::Rejected("LIMIT must be a whole number".into())),
        },
        Some(_) => return Err(QueryError::Rejected("only LIMIT n [OFFSET m] is permitted".into())),
    }
    Ok(())
}

/// The second check: walk DuckDB's own parse of `sql`.
pub fn duckdb_check(
    conn: &Connection,
    sql: &str,
    readable: &dyn Fn(&str) -> bool,
    ctes: &[String],
) -> Result<(), QueryError> {
    let json: String = conn
        .query_row("SELECT json_serialize_sql(?::VARCHAR)", [sql], |r| r.get(0))
        .map_err(|e| QueryError::Failed(e.to_string()))?;
    let v: serde_json::Value = serde_json::from_str(&json).map_err(|e| QueryError::Failed(e.to_string()))?;
    if v.get("error").and_then(|e| e.as_bool()) != Some(false) {
        let msg = v.get("error_message").and_then(|m| m.as_str()).unwrap_or("not a SELECT");
        return Err(QueryError::Rejected(format!("DuckDB does not read this as one SELECT: {msg}")));
    }
    let stmts = v.get("statements").and_then(|s| s.as_array()).map(|a| a.len()).unwrap_or(0);
    if stmts != 1 {
        return Err(QueryError::Rejected("only one SELECT statement is permitted".into()));
    }
    walk(&v, readable, ctes)
}

fn walk(v: &serde_json::Value, readable: &dyn Fn(&str) -> bool, ctes: &[String]) -> Result<(), QueryError> {
    let rej = |m: String| Err(QueryError::Rejected(format!("DuckDB check: {m}")));
    match v {
        serde_json::Value::Object(o) => {
            let s = |k: &str| o.get(k).and_then(|x| x.as_str()).unwrap_or("");
            match s("type") {
                "BASE_TABLE" => {
                    if !s("schema_name").is_empty() || !s("catalog_name").is_empty() {
                        return rej("qualified table name".into());
                    }
                    let raw = s("table_name");
                    let t = raw.to_ascii_lowercase();
                    if !plain_identifier(raw) || !(ctes.contains(&t) || readable(&t)) {
                        return rej(format!("unknown table '{t}'"));
                    }
                }
                "TABLE_FUNCTION" | "SET_OPERATION_NODE" | "RECURSIVE_CTE_NODE" | "PIVOT" | "SHOW_REF"
                | "COLUMN_DATA" => {
                    return rej(format!("{} is not permitted", s("type")));
                }
                _ => {}
            }
            match s("class") {
                "FUNCTION" | "WINDOW" => {
                    let operator = o.get("is_operator").and_then(|b| b.as_bool()).unwrap_or(false);
                    let raw = s("function_name");
                    let name = raw.to_ascii_lowercase();
                    if !s("schema").is_empty() || !s("catalog").is_empty() {
                        return rej(format!("qualified function '{name}'"));
                    }
                    // DuckDB marks a function written as an operator (`a || b`,
                    // `x ~~ 'p'`); such a name is all symbols. A word-named
                    // "operator" must still be on the allow-list (`like_escape`
                    // for `LIKE ... ESCAPE` is).
                    let symbolic = !name.is_empty() && !name.chars().any(|c| c.is_alphanumeric() || c == '_');
                    if !(operator && symbolic) && !(raw.is_ascii() && function_allowed(&name)) {
                        return rej(format!("function '{name}' is not permitted"));
                    }
                }
                "LAMBDA" | "PARAMETER" | "LAMBDA_REF" => return rej(format!("{} is not permitted", s("class"))),
                _ => {}
            }
            for x in o.values() {
                walk(x, readable, ctes)?;
            }
            Ok(())
        }
        serde_json::Value::Array(a) => {
            for x in a {
                walk(x, readable, ctes)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn days_text(days: i32) -> String {
    let (y, m, d) = civil_from_days(days);
    format!("{y:04}-{m:02}-{d:02}")
}

fn micros_text(us: i64) -> String {
    let days = us.div_euclid(86_400_000_000);
    let rem = us.rem_euclid(86_400_000_000);
    let s = rem / 1_000_000;
    let frac = rem % 1_000_000;
    let mut out = format!("{} {:02}:{:02}:{:02}", days_text(days as i32), s / 3600, (s / 60) % 60, s % 60);
    if frac != 0 {
        out.push_str(&format!(".{frac:06}"));
    }
    out
}

fn to_micros(unit: TimeUnit, v: i64) -> i64 {
    match unit {
        TimeUnit::Second => v.saturating_mul(1_000_000),
        TimeUnit::Millisecond => v.saturating_mul(1000),
        TimeUnit::Microsecond => v,
        TimeUnit::Nanosecond => v / 1000,
    }
}

fn cell(v: ValueRef<'_>) -> CellValue {
    match v {
        ValueRef::Null => CellValue::Null,
        ValueRef::Boolean(b) => CellValue::Bool(b),
        ValueRef::TinyInt(i) => CellValue::Int(i as i64),
        ValueRef::SmallInt(i) => CellValue::Int(i as i64),
        ValueRef::Int(i) => CellValue::Int(i as i64),
        ValueRef::BigInt(i) => CellValue::Int(i),
        ValueRef::UTinyInt(i) => CellValue::Int(i as i64),
        ValueRef::USmallInt(i) => CellValue::Int(i as i64),
        ValueRef::UInt(i) => CellValue::Int(i as i64),
        ValueRef::UBigInt(i) => i64::try_from(i).map(CellValue::Int).unwrap_or_else(|_| CellValue::Text(i.to_string())),
        ValueRef::HugeInt(i) => i64::try_from(i).map(CellValue::Int).unwrap_or_else(|_| CellValue::Text(i.to_string())),
        ValueRef::UHugeInt(i) => {
            i64::try_from(i).map(CellValue::Int).unwrap_or_else(|_| CellValue::Text(i.to_string()))
        }
        ValueRef::Float(f) => CellValue::Float(f as f64),
        ValueRef::Double(f) => CellValue::Float(f),
        ValueRef::Decimal(d) => {
            let s = d.to_string();
            s.parse::<f64>().map(CellValue::Float).unwrap_or(CellValue::Text(s))
        }
        ValueRef::Text(t) => CellValue::Text(String::from_utf8_lossy(t).into_owned()),
        ValueRef::Blob(b) => CellValue::Text(format!("<{} bytes>", b.len())),
        ValueRef::Date32(d) => CellValue::Text(days_text(d)),
        ValueRef::Timestamp(u, v) => CellValue::Text(micros_text(to_micros(u, v))),
        ValueRef::Time64(u, v) => {
            let us = to_micros(u, v);
            let s = us / 1_000_000;
            CellValue::Text(format!("{:02}:{:02}:{:02}", s / 3600, (s / 60) % 60, s % 60))
        }
        other => CellValue::Text(format!("{:?}", other.to_owned())),
    }
}

struct Watchdog {
    done: Option<mpsc::Sender<()>>,
    thread: Option<std::thread::JoinHandle<bool>>,
}

impl Watchdog {
    fn start(conn: &Connection, after: Duration) -> Watchdog {
        let handle = conn.interrupt_handle();
        let (tx, rx) = mpsc::channel::<()>();
        let thread = std::thread::spawn(move || match rx.recv_timeout(after) {
            Err(mpsc::RecvTimeoutError::Timeout) => {
                handle.interrupt();
                true
            }
            _ => false,
        });
        Watchdog { done: Some(tx), thread: Some(thread) }
    }

    /// Stop the watchdog; true when it fired.
    fn stop(mut self) -> bool {
        if let Some(tx) = self.done.take() {
            let _ = tx.send(());
        }
        self.thread.take().map(|t| t.join().unwrap_or(false)).unwrap_or(false)
    }
}

/// Column names, rows, and the cap that cut them.
type Fetched = (Vec<String>, Vec<Vec<CellValue>>, Option<Truncation>);

fn run(conn: &Connection, sql: &str, opts: &QueryOptions, deadline: Instant) -> Result<Fetched, QueryError> {
    let left = deadline.saturating_duration_since(Instant::now());
    let dog = Watchdog::start(conn, left);
    let result = (|| -> Result<_, duckdb::Error> {
        let mut stmt = conn.prepare(sql)?;
        let mut rows = stmt.query([])?;
        let mut out = Vec::new();
        let mut bytes = 0usize;
        let mut cut = None;
        let mut columns: Vec<String> = Vec::new();
        while let Some(row) = rows.next()? {
            if columns.is_empty() {
                columns = row.as_ref().column_names();
            }
            if out.len() >= opts.max_rows {
                cut = Some(Truncation::Rows);
                break;
            }
            let n = row.as_ref().column_count();
            let mut r = Vec::with_capacity(n);
            for i in 0..n {
                let c = cell(row.get_ref(i)?);
                bytes += c.bytes();
                r.push(c);
            }
            if bytes > opts.max_bytes {
                cut = Some(Truncation::Bytes);
                break;
            }
            out.push(r);
        }
        if columns.is_empty() {
            if let Some(s) = rows.as_ref() {
                columns = s.column_names();
            }
        }
        Ok((columns, out, cut))
    })();
    let fired = dog.stop();
    match result {
        Ok(r) => Ok(r),
        Err(_) if fired => Err(QueryError::Timeout(opts.timeout)),
        Err(e) => Err(QueryError::Failed(e.to_string())),
    }
}

impl Store {
    /// Validate and run `sql` for a caller at `opts.max_level`.
    ///
    /// The tables the caller may read are the stored and the re-read tables
    /// at or below its level, and one validator decides over both. A
    /// statement that names only stored tables runs on the shared read-only
    /// instance. One that names a re-read table runs on a throwaway in-memory
    /// instance: after validation, each such file is verified against its
    /// saved identity and replayed (or taken from the cache), the stored file
    /// is attached read-only when stored tables are named too, and the
    /// instance is locked down (no external access, configuration locked)
    /// before the statement runs, through the same checks and caps.
    pub fn query(&self, sql: &str, opts: &QueryOptions) -> Result<QueryResult, QueryError> {
        let started = Instant::now();
        let deadline = started + opts.timeout;
        self.read_gate(|conn| {
            let infos: BTreeMap<String, TableInfo> =
                self.infos_on(conn, opts.max_level, None)?.into_iter().map(|t| (t.table.to_lowercase(), t)).collect();
            Ok(self.query_over(conn, sql, opts, &infos, deadline))
        })?
    }

    fn query_over(
        &self,
        conn: Option<&Connection>,
        sql: &str,
        opts: &QueryOptions,
        infos: &BTreeMap<String, TableInfo>,
        deadline: Instant,
    ) -> Result<QueryResult, QueryError> {
        // Validation comes first: nothing is read for a statement that is
        // refused, and only tables the caller may read can be named.
        let readable = |t: &str| infos.contains_key(t);
        let v = validate(sql, &readable)?;
        let touched: Vec<&TableInfo> =
            v.tables.iter().collect::<BTreeSet<_>>().into_iter().filter_map(|t| infos.get(t)).collect();
        let reread: Vec<&TableInfo> = touched.iter().copied().filter(|t| t.placement == Placement::Reread).collect();
        let stored = touched.iter().any(|t| t.placement != Placement::Reread);
        if reread.is_empty() {
            if let Some(c) = conn {
                return query_on(c, sql, opts, infos, deadline);
            }
        }
        let files = self.materialise(&reread)?;
        if Instant::now() >= deadline {
            return Err(QueryError::Timeout(opts.timeout));
        }
        let scratch = self.scratch()?;
        let wanted: BTreeSet<&str> = reread.iter().map(|t| t.table.as_str()).collect();
        for f in &files {
            f.load_only(&scratch, &wanted)?;
        }
        if stored {
            self.attach_stored(&scratch)?;
        }
        lock_down(&scratch)?;
        query_on(&scratch, sql, opts, infos, deadline)
    }

    /// The re-read files behind `tables`, verified and materialised, within the per-query caps.
    fn materialise(&self, tables: &[&TableInfo]) -> Result<Vec<Arc<MatFile>>, QueryError> {
        let mut keys: Vec<(i64, &str)> = tables.iter().map(|t| (t.source_id, t.rel_path.as_str())).collect();
        keys.sort_unstable();
        keys.dedup();
        let caps = self.options().reread;
        if keys.len() > caps.per_query_files {
            return Err(QueryError::Rejected(format!(
                "the statement names tables of {} spreadsheet files that are read from disk on demand; at most {} may be read by one query",
                keys.len(),
                caps.per_query_files
            )));
        }
        let mut saved = Vec::new();
        for (sid, rel) in &keys {
            match self.small_file(*sid, rel)? {
                Some(f) if f.plan.is_some() => saved.push(f),
                _ => return Err(QueryError::Failed(format!("{rel}: no saved decisions"))),
            }
        }
        let bytes: u64 = saved.iter().map(|f| f.identity.size).sum();
        if bytes > caps.per_query_bytes {
            return Err(QueryError::Rejected(format!(
                "the statement would read {bytes} bytes of spreadsheet files from disk; at most {} may be read by one query",
                caps.per_query_bytes
            )));
        }
        let mut out = Vec::new();
        let mut stale = Vec::new();
        for f in saved {
            match self.materialise_one(&f)? {
                Some(m) => out.push(m),
                None => stale.push(StaleFile { source_id: f.source_id, rel_path: f.rel_path.clone() }),
            }
        }
        if !stale.is_empty() {
            return Err(QueryError::Stale(stale));
        }
        Ok(out)
    }

    /// One file: from the cache when its size and mtime still match, else
    /// re-read after checking size, mtime and content hash. `None` when the
    /// file no longer matches what was indexed (or is gone).
    fn materialise_one(&self, f: &SmallFile) -> crate::Result<Option<Arc<MatFile>>> {
        let path = std::path::Path::new(&f.path);
        let Ok((size, mtime)) = reread::stat(path) else { return Ok(None) };
        if size != f.identity.size || mtime != f.identity.mtime_ns {
            return Ok(None);
        }
        let hit = self.cache().lock().map_err(|_| crate::Error::Meta("cache lock poisoned".into()))?.get(
            f.source_id,
            &f.rel_path,
            &f.identity,
        );
        if let Some(m) = hit {
            return Ok(Some(m));
        }
        let Some(plan) = &f.plan else { return Ok(None) };
        // Hash and replay one snapshot of the bytes, so the rows come from
        // exactly the content that was verified.
        let Ok(bytes) = std::fs::read(path) else { return Ok(None) };
        if bytes.len() as u64 != f.identity.size || blake3::hash(&bytes).to_hex().as_str() != f.identity.hash {
            return Ok(None);
        }
        let m = if plan.json {
            MatFile::read_json(f.source_id, &f.rel_path, f.identity.clone(), plan, &bytes)?
        } else {
            let Some(fmt) = path.extension().and_then(|e| e.to_str()).and_then(Format::from_extension) else {
                return Ok(None);
            };
            let mut src = read::open_bytes(path, bytes, fmt, self.options().read)?;
            MatFile::read(f.source_id, &f.rel_path, f.identity.clone(), plan, src.as_mut())?
        };
        let m = Arc::new(m);
        if let Ok(mut c) = self.cache().lock() {
            c.put(m.clone());
        }
        Ok(Some(m))
    }
}

/// The engine layer for an instance built for one query: after this no file
/// can be read or written and no setting changed, so what the validated
/// statement can reach is the tables loaded into it and, read-only, the
/// attached store.
pub(crate) fn lock_down(conn: &Connection) -> Result<(), QueryError> {
    conn.execute_batch("SET enable_external_access = false; SET lock_configuration = true;")
        .map_err(|e| QueryError::Failed(e.to_string()))
}

fn query_on(
    conn: &Connection,
    sql: &str,
    opts: &QueryOptions,
    infos: &BTreeMap<String, TableInfo>,
    deadline: Instant,
) -> Result<QueryResult, QueryError> {
    let readable = |t: &str| infos.contains_key(t);
    let v = validate(sql, &readable)?;
    let mut q = v.query.clone();
    let uncapped = q.to_string();
    cap_limit(&mut q, opts.max_rows as u64 + 1)?;
    let rendered = q.to_string();
    duckdb_check(conn, &rendered, &readable, &v.ctes)?;
    let (columns, rows, truncated) = run(conn, &rendered, opts, deadline)?;
    let total_rows = match truncated {
        None => Some(rows.len() as u64),
        Some(_) if opts.count_total => {
            let count_sql = format!("SELECT count(*) FROM ({uncapped}) AS _counted");
            duckdb_check(conn, &count_sql, &readable, &v.ctes)?;
            let (_, r, _) = run(conn, &count_sql, &QueryOptions { max_rows: 1, ..*opts }, deadline)?;
            match r.first().and_then(|r| r.first()) {
                Some(CellValue::Int(n)) => Some(*n as u64),
                _ => None,
            }
        }
        Some(_) => None,
    };
    let touched: BTreeSet<&String> = v.tables.iter().collect();
    let tables = touched
        .into_iter()
        .filter_map(|t| infos.get(t))
        .map(|i| TableRef {
            table: i.table.clone(),
            source_id: i.source_id,
            rel_path: i.rel_path.clone(),
            sheet: i.sheet.clone(),
            warnings: i.warnings.clone(),
        })
        .collect();
    Ok(QueryResult { columns, rows, total_rows, truncated, sql_executed: rendered, tables })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::panic)]
    use super::*;
    use crate::store::StoreOptions;

    /// The engine-level layer on its own: even SQL that skipped validation cannot
    /// write, read files, change settings or load extensions on the query instance.
    #[test]
    fn the_query_instance_is_locked_down() {
        the_query_instance_is_locked_down_with(None);
        the_query_instance_is_locked_down_with(Some(secrets::StoreKey::from_bytes([9; 32])));
    }

    fn the_query_instance_is_locked_down_with(key: Option<secrets::StoreKey>) {
        let dir = tempfile::tempdir().unwrap();
        let opts = StoreOptions { reread: crate::store::RereadOptions::never(), key, ..Default::default() };
        let store = Store::open(dir.path().join("t.duckdb"), opts).unwrap();
        let outside = dir.path().join("x.csv");
        std::fs::write(&outside, "a\n1\n").unwrap();
        store.ingest(&crate::store::SourceFile { source_id: 1, rel_path: "x.csv", path: &outside, level: 0 }).unwrap();
        let p = outside.display().to_string();
        store
            .with_reader(|c| {
                for sql in [
                    format!("SELECT * FROM read_csv('{p}')"),
                    format!("SELECT * FROM '{p}'"),
                    format!("COPY (SELECT 1) TO '{p}.out'"),
                    "CREATE TABLE z (a INT)".to_string(),
                    "INSERT INTO _tabular_meta VALUES ('a', 'b')".to_string(),
                    "SET enable_external_access = true".to_string(),
                    "SET memory_limit = '64GB'".to_string(),
                    "INSTALL httpfs".to_string(),
                    "LOAD httpfs".to_string(),
                    format!("ATTACH '{p}.db' AS y"),
                ] {
                    assert!(c.execute_batch(&sql).is_err(), "ran on the query instance: {sql}");
                }
                Ok(())
            })
            .unwrap();
        assert!(!std::path::Path::new(&format!("{p}.out")).exists());
    }

    /// The engine layer of the per-query instance used for re-read tables, on
    /// its own: after `lock_down`, SQL that skipped validation cannot read or
    /// write files, change settings, load extensions, attach, or write to the
    /// attached store. Only the instance's own in-memory tables, which live
    /// for one query, can be changed.
    #[test]
    fn the_per_query_instance_is_locked_down() {
        the_per_query_instance_is_locked_down_with(None);
        the_per_query_instance_is_locked_down_with(Some(secrets::StoreKey::from_bytes([9; 32])));
    }

    fn the_per_query_instance_is_locked_down_with(key: Option<secrets::StoreKey>) {
        let dir = tempfile::tempdir().unwrap();
        let opts = StoreOptions { reread: crate::store::RereadOptions::never(), key, ..Default::default() };
        let store = Store::open(dir.path().join("t.duckdb"), opts).unwrap();
        let outside = dir.path().join("x.csv");
        std::fs::write(&outside, "a\n1\n").unwrap();
        let t = store
            .ingest(&crate::store::SourceFile { source_id: 1, rel_path: "x.csv", path: &outside, level: 0 })
            .unwrap()
            .tables
            .remove(0);
        let p = outside.display().to_string();
        let c = store.scratch().unwrap();
        c.execute_batch("CREATE TABLE mine (a INT); INSERT INTO mine VALUES (1);").unwrap();
        store.attach_stored(&c).unwrap();
        lock_down(&c).unwrap();
        // Unqualified names reach both catalogs.
        let n: i64 = c.query_row(&format!("SELECT count(*) FROM {t}, mine"), [], |r| r.get(0)).unwrap();
        assert_eq!(n, 1);
        for sql in [
            format!("SELECT * FROM read_csv('{p}')"),
            format!("SELECT * FROM '{p}'"),
            format!("COPY (SELECT 1) TO '{p}.out'"),
            format!("COPY mine TO '{p}.out'"),
            "CREATE TABLE stored.z (a INT)".to_string(),
            format!("INSERT INTO {t} VALUES (1, 1)"),
            format!("DELETE FROM {t}"),
            format!("DROP TABLE {t}"),
            "INSERT INTO _tabular_meta VALUES ('a', 'b')".to_string(),
            "SET enable_external_access = true".to_string(),
            "SET memory_limit = '64GB'".to_string(),
            // (`SET search_path` is a session setting that `lock_configuration`
            // does not cover; it only reorders name lookup between the two
            // catalogs, and no `SET` passes validation.)
            "INSTALL httpfs".to_string(),
            "LOAD httpfs".to_string(),
            format!("ATTACH '{p}.db' AS y"),
        ] {
            assert!(c.execute_batch(&sql).is_err(), "ran on the per-query instance: {sql}");
        }
        assert!(!std::path::Path::new(&format!("{p}.out")).exists());
        assert!(!std::path::Path::new(&format!("{p}.db")).exists());
    }

    #[test]
    fn duckdb_layer_catches_what_it_sees() {
        let c = Connection::open_in_memory().unwrap();
        let readable = |t: &str| t == "sales";
        duckdb_check(
            &c,
            "SELECT region, count(*), sum(units) FROM sales WHERE region LIKE 'N%' GROUP BY 1",
            &readable,
            &[],
        )
        .unwrap();
        duckdb_check(&c, "SELECT extract(year FROM d), d + INTERVAL 1 DAY FROM sales", &readable, &[]).unwrap();
        for bad in [
            "SELECT * FROM other",
            "SELECT * FROM main.sales",
            "SELECT * FROM read_csv('x')",
            "SELECT getenv('HOME') FROM sales",
            "SELECT * FROM sales UNION SELECT * FROM sales",
            "DELETE FROM sales",
            "SELECT 1; SELECT 2",
            // What sqlparser may read as something else, DuckDB reads as a
            // function or a table, and this layer refuses it on its own.
            "SELECT 'HOME'.getenv()",
            "SELECT region.current_setting() FROM sales",
            "SELECT * FROM (DESCRIBE other)",
            "SELECT * FROM (SUMMARIZE sales)",
            "SELECT * FROM sales WHERE units IN (TABLE other)",
            "SELECT 1 IN (FROM other)",
            "SELECT * FROM sales, sales.l",
            "SELECT * FROM sales, unnest([1])",
            "SELECT * FROM \"\u{212A}\"",
            "SELECT list_transform([1], x -> x + 1)",
            "SELECT * FROM sales WHERE units = ?",
        ] {
            assert!(matches!(duckdb_check(&c, bad, &readable, &[]), Err(QueryError::Rejected(_))), "{bad}");
        }
        // Operators reach DuckDB as functions with symbolic names; they pass,
        // and a word-named one passes only from the allow-list.
        duckdb_check(&c, "SELECT region || 'x', units % 2, units // 2, region ~~ 'a%', region ILIKE 'a', 'a' ^@ 'b', -units FROM sales", &readable, &[]).unwrap();
        duckdb_check(&c, "SELECT region LIKE 'a!%' ESCAPE '!' FROM sales", &readable, &[]).unwrap();
        duckdb_check(&c, "SELECT ('x').lower(), upper(region) FROM sales", &readable, &[]).unwrap();
        // DuckDB records `column.method()` with the column as the function's
        // schema, so it is refused as qualified: conservative, and harmless.
        assert!(duckdb_check(&c, "SELECT region.upper() FROM sales", &readable, &[]).is_err());
    }

    /// The function allow-list only holds names DuckDB knows as scalar,
    /// aggregate or window functions (or macros), so no entry silently names
    /// something else, such as a table function.
    #[test]
    fn every_allowed_function_is_an_ordinary_function() {
        let c = Connection::open_in_memory().unwrap();
        let mut stmt = c
            .prepare("SELECT DISTINCT function_name, function_type FROM duckdb_functions() WHERE function_type NOT IN ('table', 'table_macro', 'pragma')")
            .unwrap();
        let known: BTreeSet<String> =
            stmt.query_map([], |r| r.get::<_, String>(0)).unwrap().map(|r| r.unwrap()).collect();
        let mut stmt = c.prepare("SELECT DISTINCT function_name FROM duckdb_functions() WHERE function_type IN ('table', 'table_macro', 'pragma')").unwrap();
        let tables: BTreeSet<String> =
            stmt.query_map([], |r| r.get::<_, String>(0)).unwrap().map(|r| r.unwrap()).collect();
        // Spelled as syntax or rewritten by DuckDB's parser, not listed in the catalog.
        let syntax = [
            "extract",
            "position",
            "if",
            "iif",
            "current_date",
            "current_timestamp",
            "ceiling",
            "substring",
            "trim",
            "ltrim",
            "rtrim",
            "coalesce",
            "ifnull",
            "today",
            "percentile_cont",
            "percentile_disc",
        ];
        let bad: Vec<_> = super::super::validate::ALLOWED_FUNCTIONS
            .iter()
            // `repeat` is both a scalar and a table function; FROM refuses the latter.
            .filter(|f| !(known.contains(**f) || syntax.contains(f)) || (tables.contains(**f) && !known.contains(**f)))
            .collect();
        assert!(bad.is_empty(), "not ordinary DuckDB functions: {bad:?}");
    }
}
