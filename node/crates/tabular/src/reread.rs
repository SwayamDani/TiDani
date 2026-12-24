//! Small files are not copied into the store. Their normalisation decisions
//! (table bounds, header rows, excluded rows, column types and conversions)
//! are saved as a [`ReplayPlan`]; at query time the file is verified against
//! its saved identity, read again and normalised with those decisions into
//! memory ([`MatFile`]), and loaded into a throwaway in-memory DuckDB
//! instance for the one query. Large files go through the same replay when
//! they are copied, so a table holds the same rows whichever way it is kept.
//!
//! A small LRU of materialised files with a byte ceiling ([`MatCache`]) makes
//! repeated questions about the same sheet cheap.

use std::collections::VecDeque;
use std::path::Path;
use std::sync::Arc;
use std::time::UNIX_EPOCH;

use duckdb::types::Value;
use duckdb::Connection;
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::infer::{convert, ColType, Conversion};
use crate::layout::Router;
use crate::normalize::FilePlan;
use crate::read::{Flow, Merge, Source};
use crate::store::quote_ident;

/// A column as it is converted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplayColumn {
    /// 0-based sheet column.
    pub col: u32,
    /// SQL name.
    pub name: String,
    /// Stored type.
    pub ty: ColType,
    /// How cells are converted.
    pub conv: Conversion,
    /// JSON only: the key the value is read from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// JSON only: the type DuckDB inferred at ingest; the text read is cast to it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cast: Option<String>,
}

/// A table's saved decisions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplayTable {
    /// Table name.
    pub name: String,
    /// Column group within the sheet.
    pub group: usize,
    /// First data row (1-based).
    pub first_row: u32,
    /// Last data row.
    pub last_row: u32,
    /// Rows inside the range that are not data (totals, repeated headers, notes).
    pub skipped: Vec<u32>,
    /// Columns, without `_row`.
    pub columns: Vec<ReplayColumn>,
}

/// A sheet's saved decisions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplaySheet {
    /// 0-based sheet position.
    pub index: usize,
    /// Column groups.
    pub groups: Vec<(u32, Option<u32>)>,
    /// Merged cells as `[first_row, first_col, last_row, last_col]`, 0-based.
    pub merges: Vec<[u32; 4]>,
    /// Tables in the order of the sheet's layout.
    pub tables: Vec<ReplayTable>,
}

/// Everything needed to rebuild a file's tables from its bytes without pass 1.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplayPlan {
    /// Sheets with at least one table.
    pub sheets: Vec<ReplaySheet>,
    /// A JSON file (one table of records) rather than a sheet file.
    #[serde(default)]
    pub json: bool,
}

impl ReplayPlan {
    /// The decisions of pass 1, with table names chosen by `name(sheet_index, table_number)`.
    pub fn from_plan(p: &FilePlan, name: impl Fn(usize, usize) -> String) -> ReplayPlan {
        let sheets = p
            .sheets
            .iter()
            .filter(|s| !s.layout.tables.is_empty())
            .map(|s| ReplaySheet {
                index: s.info.index,
                groups: s.groups.clone(),
                merges: s.merges.iter().map(|m| [m.first_row, m.first_col, m.last_row, m.last_col]).collect(),
                tables: s
                    .layout
                    .tables
                    .iter()
                    .enumerate()
                    .map(|(i, t)| ReplayTable {
                        name: name(s.info.index, i + 1),
                        group: t.group,
                        first_row: t.first_row,
                        last_row: t.last_row,
                        skipped: t.skipped.iter().map(|(n, _)| *n).collect(),
                        columns: t
                            .columns
                            .iter()
                            .zip(&t.decisions)
                            .map(|(c, d)| ReplayColumn {
                                col: c.col,
                                name: c.name.clone(),
                                ty: d.ty,
                                conv: d.conv,
                                key: None,
                                cast: None,
                            })
                            .collect(),
                    })
                    .collect(),
            })
            .collect();
        ReplayPlan { sheets, json: false }
    }

    /// A JSON file's one table: each column's key, SQL name and the type DuckDB inferred.
    pub fn for_json(name: String, columns: &[(String, String, String)]) -> ReplayPlan {
        let conv = Conversion { comma_decimal: false, date_order: crate::lex::DateOrder::DayFirst };
        let columns = columns
            .iter()
            .enumerate()
            .map(|(i, (key, name, ty))| ReplayColumn {
                col: i as u32,
                name: name.clone(),
                ty: ColType::Text,
                conv,
                key: Some(key.clone()),
                cast: Some(ty.clone()),
            })
            .collect();
        let table = ReplayTable { name, group: 0, first_row: 1, last_row: u32::MAX, skipped: Vec::new(), columns };
        ReplayPlan {
            sheets: vec![ReplaySheet { index: 0, groups: vec![(0, None)], merges: Vec::new(), tables: vec![table] }],
            json: true,
        }
    }

    /// The records of a JSON file (an array of objects, one object, or one
    /// object per line), each as `_row` (1-based position) and the columns'
    /// values as text, for [`MatFile::load`] to cast to the saved types.
    pub fn replay_json(&self, bytes: &[u8], emit: &mut dyn FnMut(usize, Vec<Value>) -> Result<()>) -> Result<()> {
        let Some(t) = self.tables().next() else { return Ok(()) };
        let records: Vec<serde_json::Value> = match serde_json::from_slice::<serde_json::Value>(bytes) {
            Ok(serde_json::Value::Array(a)) => a,
            Ok(o @ serde_json::Value::Object(_)) => vec![o],
            Ok(_) => return Err(Error::Read("JSON is not records".into())),
            Err(_) => {
                let text = std::str::from_utf8(bytes).map_err(|e| Error::Read(e.to_string()))?;
                text.lines()
                    .filter(|l| !l.trim().is_empty())
                    .map(|l| serde_json::from_str(l).map_err(|e| Error::Read(e.to_string())))
                    .collect::<Result<_>>()?
            }
        };
        for (i, rec) in records.iter().enumerate() {
            let serde_json::Value::Object(o) = rec else {
                return Err(Error::Read("JSON record is not an object".into()));
            };
            let mut vals = Vec::with_capacity(t.columns.len() + 1);
            vals.push(Value::Int(i as i32 + 1));
            for c in &t.columns {
                vals.push(match c.key.as_ref().and_then(|k| o.get(k)) {
                    None | Some(serde_json::Value::Null) => Value::Null,
                    Some(serde_json::Value::String(s)) => Value::Text(s.clone()),
                    Some(serde_json::Value::Bool(b)) => Value::Text(b.to_string()),
                    Some(serde_json::Value::Number(n)) => Value::Text(n.to_string()),
                    Some(v) => Value::Text(v.to_string()),
                });
            }
            emit(0, vals)?;
        }
        Ok(())
    }

    /// Every table, in order.
    pub fn tables(&self) -> impl Iterator<Item = &ReplayTable> {
        self.sheets.iter().flat_map(|s| s.tables.iter())
    }

    /// Stream `src` through the saved decisions. `emit(t, row)` receives the
    /// table's position in [`ReplayPlan::tables`] and the converted row, `_row` first.
    pub fn replay(&self, src: &mut dyn Source, emit: &mut dyn FnMut(usize, Vec<Value>) -> Result<()>) -> Result<()> {
        let mut base = 0;
        for sheet in &self.sheets {
            if sheet.tables.iter().any(|t| t.group >= sheet.groups.len()) {
                return Err(Error::Meta("saved plan names a column group the sheet does not have".into()));
            }
            let merges = sheet
                .merges
                .iter()
                .map(|m| Merge { first_row: m[0], first_col: m[1], last_row: m[2], last_col: m[3] })
                .collect();
            let parts = sheet.tables.iter().map(|t| (t.group, t.first_row, t.last_row, t.skipped.clone())).collect();
            let mut router = Router::from_parts(sheet.groups.clone(), parts, merges);
            let tables = &sheet.tables;
            src.scan(sheet.index, &mut |row| {
                for (ti, r) in router.route(row) {
                    let t = &tables[ti];
                    let mut vals: Vec<Value> = Vec::with_capacity(t.columns.len() + 1);
                    vals.push(Value::Int(r.number as i32));
                    for c in &t.columns {
                        vals.push(convert(r.get(c.col as usize), c.ty, &c.conv));
                    }
                    emit(base + ti, vals)?;
                }
                Ok(Flow::Continue)
            })?;
            base += sheet.tables.len();
        }
        Ok(())
    }
}

/// `CREATE TABLE` for a replayed table: `_row INTEGER` then the columns.
pub(crate) fn create_sql(t: &ReplayTable) -> String {
    let mut cols = vec!["\"_row\" INTEGER".to_string()];
    for c in &t.columns {
        cols.push(format!("{} {}", quote_ident(&c.name), c.ty.sql()));
    }
    format!("CREATE TABLE {} ({})", quote_ident(&t.name), cols.join(", "))
}

/// What a file looked like when it was read: checked before its saved
/// decisions are used again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Identity {
    /// Bytes.
    pub size: u64,
    /// Modification time, nanoseconds since the Unix epoch.
    pub mtime_ns: i64,
    /// blake3 of the bytes, hex.
    pub hash: String,
}

/// Size and modification time of `path`.
pub fn stat(path: &Path) -> Result<(u64, i64)> {
    let m = std::fs::metadata(path)?;
    let mtime = m.modified()?.duration_since(UNIX_EPOCH).map(|d| d.as_nanos() as i64).unwrap_or(0);
    Ok((m.len(), mtime))
}

/// A small file's tables, read and normalised into memory.
#[derive(Debug)]
pub struct MatFile {
    /// Watch source.
    pub source_id: i64,
    /// Relative path.
    pub rel_path: String,
    /// The identity the rows were read under.
    pub identity: Identity,
    /// Tables in plan order.
    pub tables: Vec<MatTable>,
    /// Estimated heap bytes.
    pub bytes: usize,
}

/// One materialised table.
#[derive(Debug)]
pub struct MatTable {
    /// Its plan.
    pub plan: ReplayTable,
    /// Rows, `_row` first.
    pub rows: Vec<Vec<Value>>,
}

fn value_bytes(v: &Value) -> usize {
    std::mem::size_of::<Value>()
        + match v {
            Value::Text(s) => s.capacity(),
            _ => 0,
        }
}

impl MatFile {
    /// Read `src` through `plan` into memory.
    pub fn read(
        source_id: i64,
        rel_path: &str,
        identity: Identity,
        plan: &ReplayPlan,
        src: &mut dyn Source,
    ) -> Result<MatFile> {
        let mut tables: Vec<MatTable> = plan.tables().map(|t| MatTable { plan: t.clone(), rows: Vec::new() }).collect();
        let mut bytes = 0usize;
        plan.replay(src, &mut |ti, row| {
            bytes += std::mem::size_of::<Vec<Value>>() + row.iter().map(value_bytes).sum::<usize>();
            tables[ti].rows.push(row);
            Ok(())
        })?;
        Ok(MatFile { source_id, rel_path: rel_path.to_string(), identity, tables, bytes })
    }

    /// Create and fill this file's tables on `conn`.
    pub fn load(&self, conn: &Connection) -> Result<()> {
        self.load_where(conn, |_| true)
    }

    /// Create and fill only the tables named in `names` (lower case).
    pub fn load_only(&self, conn: &Connection, names: &std::collections::BTreeSet<&str>) -> Result<()> {
        self.load_where(conn, |n| names.iter().any(|w| w.eq_ignore_ascii_case(n)))
    }

    fn load_where(&self, conn: &Connection, keep: impl Fn(&str) -> bool) -> Result<()> {
        for t in self.tables.iter().filter(|t| keep(&t.plan.name)) {
            let casts = t.plan.columns.iter().any(|c| c.cast.is_some());
            // JSON values arrive as text and are cast to the saved types, so
            // DuckDB's own conversions apply exactly as when it read the file.
            let target = if casts { format!("_stage_{}", t.plan.name) } else { t.plan.name.clone() };
            let mut staged = t.plan.clone();
            staged.name = target.clone();
            conn.execute_batch(&create_sql(&staged))?;
            let mut app = conn.appender(&target)?;
            for r in &t.rows {
                app.append_row(duckdb::appender_params_from_iter(r.iter()))?;
            }
            app.flush()?;
            drop(app);
            if casts {
                let mut cols = vec!["\"_row\"".to_string()];
                for c in &t.plan.columns {
                    let q = quote_ident(&c.name);
                    match &c.cast {
                        Some(ty) => {
                            if !safe_type(ty) {
                                return Err(Error::Meta(format!("saved type '{ty}' is not a plain type name")));
                            }
                            cols.push(format!("CAST({q} AS {ty}) AS {q}"));
                        }
                        None => cols.push(q),
                    }
                }
                conn.execute_batch(&format!(
                    "CREATE TABLE {} AS SELECT {} FROM {}; DROP TABLE {};",
                    quote_ident(&t.plan.name),
                    cols.join(", "),
                    quote_ident(&target),
                    quote_ident(&target)
                ))?;
            }
        }
        Ok(())
    }

    /// Read a JSON file's bytes through `plan` into memory.
    pub fn read_json(
        source_id: i64,
        rel_path: &str,
        identity: Identity,
        plan: &ReplayPlan,
        bytes: &[u8],
    ) -> Result<MatFile> {
        let mut tables: Vec<MatTable> = plan.tables().map(|t| MatTable { plan: t.clone(), rows: Vec::new() }).collect();
        let mut size = 0usize;
        plan.replay_json(bytes, &mut |ti, row| {
            size += std::mem::size_of::<Vec<Value>>() + row.iter().map(value_bytes).sum::<usize>();
            if let Some(t) = tables.get_mut(ti) {
                t.rows.push(row);
            }
            Ok(())
        })?;
        Ok(MatFile { source_id, rel_path: rel_path.to_string(), identity, tables, bytes: size })
    }
}

/// A type name as DuckDB's DESCRIBE prints a scalar type (`BIGINT`, `DECIMAL(18,3)`, `TIMESTAMP WITH TIME ZONE`).
fn safe_type(t: &str) -> bool {
    !t.is_empty() && t.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '(' | ')' | ',' | ' '))
}

impl MatFile {}

/// Most recently used materialised files, bounded by count and estimated bytes.
#[derive(Debug)]
pub struct MatCache {
    max_files: usize,
    max_bytes: usize,
    entries: VecDeque<Arc<MatFile>>,
}

impl MatCache {
    /// An empty cache.
    pub fn new(max_files: usize, max_bytes: usize) -> MatCache {
        MatCache { max_files, max_bytes, entries: VecDeque::new() }
    }

    /// The entry for a file read under `identity`, made most recent.
    pub fn get(&mut self, source_id: i64, rel_path: &str, identity: &Identity) -> Option<Arc<MatFile>> {
        let i = self.entries.iter().position(|e| e.source_id == source_id && e.rel_path == rel_path)?;
        let e = self.entries.remove(i)?;
        if &e.identity != identity {
            return None;
        }
        self.entries.push_front(e.clone());
        Some(e)
    }

    /// Keep `f` (unless it alone exceeds the ceiling), evicting the least recent.
    pub fn put(&mut self, f: Arc<MatFile>) {
        self.forget(f.source_id, &f.rel_path);
        if f.bytes > self.max_bytes || self.max_files == 0 {
            return;
        }
        self.entries.push_front(f);
        while self.entries.len() > self.max_files || self.bytes() > self.max_bytes {
            self.entries.pop_back();
        }
    }

    /// Drop a file's entry.
    pub fn forget(&mut self, source_id: i64, rel_path: &str) {
        self.entries.retain(|e| !(e.source_id == source_id && e.rel_path == rel_path));
    }

    /// Estimated bytes held.
    pub fn bytes(&self) -> usize {
        self.entries.iter().map(|e| e.bytes).sum()
    }

    /// Files held.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Nothing held.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn mat(rel: &str, bytes: usize) -> Arc<MatFile> {
        Arc::new(MatFile {
            source_id: 1,
            rel_path: rel.into(),
            identity: Identity { size: 1, mtime_ns: 1, hash: "h".into() },
            tables: Vec::new(),
            bytes,
        })
    }

    #[test]
    fn cache_evicts_least_recent_by_count_and_bytes() {
        let id = Identity { size: 1, mtime_ns: 1, hash: "h".into() };
        let mut c = MatCache::new(2, 100);
        c.put(mat("a", 10));
        c.put(mat("b", 10));
        assert!(c.get(1, "a", &id).is_some());
        c.put(mat("c", 10));
        assert!(c.get(1, "b", &id).is_none(), "b was least recent");
        assert_eq!(c.len(), 2);
        c.put(mat("d", 95));
        assert_eq!(c.len(), 1, "the byte ceiling evicts");
        c.put(mat("e", 101));
        assert!(c.get(1, "e", &id).is_none(), "an entry above the ceiling is not kept");
        // Another identity is a miss and drops the stale entry.
        let other = Identity { size: 2, ..id.clone() };
        assert!(c.get(1, "d", &other).is_none());
        assert!(c.is_empty());
    }
}
