//! Keyword index on SQLite FTS5: contentless, deletable, no positions.
//!
//! ```sql
//! CREATE VIRTUAL TABLE lexical USING fts5(terms, content='', contentless_delete=1,
//!                                         detail=none, tokenize='terms');
//! ```
//!
//! With `detail=none` FTS5 stores, per term, only the ascending list of row ids
//! (delta-encoded varints). Its built-in `bm25()` then returns 0 for every row,
//! because it derives term frequency from positions (measured; see the README).
//! Ranking is therefore done here: document-at-a-time BM25 over the per-term
//! row-id lists with MaxScore pruning, document lengths from `texts.len`, and
//! the caller's level filter applied before a document can enter the top k.
//! Term frequency inside a chunk is not available and is taken as 1.
//! English function words (`stop`) are not stored at all, which is the largest single cut left after dropping positions.

use super::{Compaction, KeywordIndex, MatchMode, QueryTerm, ScoredDoc, ScoringContext};
use crate::error::Result;
use rusqlite::{ffi, params, Connection, OptionalExtension};
use std::cmp::Ordering;
use std::collections::BinaryHeap;
use std::ffi::{c_int, CStr, CString};

/// Work counters for benchmarks (compiled to nothing without `bench`).
pub mod probe {
    use std::sync::atomic::{AtomicU64, Ordering};
    pub static REFILLS: AtomicU64 = AtomicU64::new(0);
    pub static ROWS: AtomicU64 = AtomicU64::new(0);
    pub static SCORED: AtomicU64 = AtomicU64::new(0);
    pub static VISIBLE: AtomicU64 = AtomicU64::new(0);
    #[inline(always)]
    pub(crate) fn bump(_c: &AtomicU64, _n: u64) {
        #[cfg(feature = "bench")]
        _c.fetch_add(_n, Ordering::Relaxed);
    }
    /// (refills, rows fetched, documents scored, visibility checks), reset to 0.
    pub fn take() -> (u64, u64, u64, u64) {
        (
            REFILLS.swap(0, Ordering::Relaxed),
            ROWS.swap(0, Ordering::Relaxed),
            SCORED.swap(0, Ordering::Relaxed),
            VISIBLE.swap(0, Ordering::Relaxed),
        )
    }
}

const K1: f64 = 1.2;
const B: f64 = 0.75;
/// Largest result list a search returns.
pub const MAX_LIMIT: usize = 10_000;

#[derive(Debug, Default, Clone)]
pub struct Fts5Keyword {
    /// Remove a deleted row's entries from the index pages at delete time
    /// instead of writing tombstones that wait for a merge. Costs write time;
    /// see the README for the measurement.
    pub secure_delete: bool,
}

pub(crate) fn match_expr(t: &QueryTerm) -> String {
    let mut s = String::with_capacity(t.term.len() + 4);
    s.push('"');
    s.push_str(&t.term.replace('"', "\"\""));
    s.push('"');
    if t.prefix {
        s.push_str(" *");
    }
    s
}

/// Forward cursor over one term's row ids, ascending. Holds one live FTS5
/// statement and steps it (a fraction of a microsecond per row id); a seek
/// far ahead restarts the statement at the target instead (a restart costs
/// about as much as stepping a few hundred rows, measured).
struct Cursor {
    expr: CString,
    idf: f64,
    stmt: *mut ffi::sqlite3_stmt,
    cur: Option<i64>,
    started: bool,
    /// Rows stepped since the last restart and where that run began, to
    /// estimate how many rows a seek would step over.
    stepped: u64,
    first: i64,
}

/// Restart the statement rather than step when a seek would pass more rows.
const RESTART_ROWS: f64 = 256.0;

fn sqlite_err(conn: &Connection, rc: c_int) -> crate::Error {
    let msg = unsafe { CStr::from_ptr(ffi::sqlite3_errmsg(conn.handle())) }.to_string_lossy().into_owned();
    rusqlite::Error::SqliteFailure(ffi::Error::new(rc), Some(msg)).into()
}

impl Cursor {
    fn new(expr: String, idf: f64) -> Cursor {
        Cursor {
            expr: CString::new(expr).unwrap_or_default(),
            idf,
            stmt: std::ptr::null_mut(),
            cur: None,
            started: false,
            stepped: 0,
            first: 0,
        }
    }

    /// (Re)starts the statement at the first row id greater than `after`.
    fn open(&mut self, conn: &Connection, after: i64) -> Result<()> {
        probe::bump(&probe::REFILLS, 1);
        // SAFETY: `stmt` belongs to `conn`, which outlives the cursor (both
        // live inside one `search` call); `expr` outlives the statement.
        unsafe {
            if self.stmt.is_null() {
                let sql = c"SELECT rowid FROM lexical WHERE lexical MATCH ?1 AND rowid > ?2";
                let rc = ffi::sqlite3_prepare_v2(conn.handle(), sql.as_ptr(), -1, &mut self.stmt, std::ptr::null_mut());
                if rc != ffi::SQLITE_OK {
                    return Err(sqlite_err(conn, rc));
                }
                ffi::sqlite3_bind_text(self.stmt, 1, self.expr.as_ptr(), -1, ffi::SQLITE_STATIC());
            } else {
                ffi::sqlite3_reset(self.stmt);
            }
            ffi::sqlite3_bind_int64(self.stmt, 2, after);
        }
        self.started = true;
        self.stepped = 0;
        self.step(conn)?;
        if let Some(c) = self.cur {
            self.first = c;
        }
        Ok(())
    }

    fn step(&mut self, conn: &Connection) -> Result<()> {
        let rc = unsafe { ffi::sqlite3_step(self.stmt) };
        match rc {
            ffi::SQLITE_ROW => {
                probe::bump(&probe::ROWS, 1);
                self.cur = Some(unsafe { ffi::sqlite3_column_int64(self.stmt, 0) });
                self.stepped += 1;
                Ok(())
            }
            ffi::SQLITE_DONE => {
                self.cur = None;
                Ok(())
            }
            rc => Err(sqlite_err(conn, rc)),
        }
    }

    fn current(&mut self, conn: &Connection) -> Result<Option<i64>> {
        if !self.started {
            self.open(conn, i64::MIN)?;
        }
        Ok(self.cur)
    }

    fn advance(&mut self, conn: &Connection) -> Result<()> {
        if self.cur.is_some() {
            self.step(conn)?;
        }
        Ok(())
    }

    /// Moves to the first row id `>= target` and returns it.
    fn seek(&mut self, conn: &Connection, target: i64) -> Result<Option<i64>> {
        if !self.started {
            self.open(conn, target - 1)?;
            return Ok(self.cur);
        }
        loop {
            let Some(c) = self.cur else { return Ok(None) };
            if c >= target {
                return Ok(Some(c));
            }
            let span = (c - self.first).max(1) as f64;
            let density = (self.stepped as f64 / span).clamp(1.0 / 64.0, 1.0);
            if (target - c) as f64 * density > RESTART_ROWS {
                self.open(conn, target - 1)?;
            } else {
                self.step(conn)?;
            }
        }
    }
}

impl Drop for Cursor {
    fn drop(&mut self) {
        if !self.stmt.is_null() {
            unsafe { ffi::sqlite3_finalize(self.stmt) };
        }
    }
}

#[derive(PartialEq)]
struct Entry(ScoredDoc);
impl Eq for Entry {}
impl PartialOrd for Entry {
    fn partial_cmp(&self, o: &Self) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}
impl Ord for Entry {
    // Min-heap on score; on equal scores the larger doc id is "smaller", so
    // results are deterministic and favour older documents.
    fn cmp(&self, o: &Self) -> Ordering {
        o.0.score.total_cmp(&self.0.score).then(self.0.doc.cmp(&o.0.doc))
    }
}

fn idf(n: u64, df: u64) -> f64 {
    let (n, df) = (n as f64, df as f64);
    (1.0 + (n - df + 0.5) / (df + 0.5)).ln()
}

impl KeywordIndex for Fts5Keyword {
    fn backend(&self) -> &'static str {
        "fts5-none-2"
    }

    fn table_prefix(&self) -> &'static str {
        "lexical"
    }

    fn prepare_connection(&self, conn: &Connection) -> Result<()> {
        super::fts_tokenizer::register(conn)?;
        Ok(())
    }

    fn create(&self, conn: &Connection) -> Result<()> {
        conn.execute_batch(
            "CREATE VIRTUAL TABLE lexical USING fts5(terms, content='', contentless_delete=1, detail=none, tokenize='terms');
             CREATE VIRTUAL TABLE lexical_vocab USING fts5vocab(lexical, 'row');",
        )?;
        if self.secure_delete {
            conn.execute("INSERT INTO lexical(lexical, rank) VALUES ('secure-delete', 1)", [])?;
        }
        Ok(())
    }

    fn insert(&self, tx: &Connection, doc: i64, terms: &[&str]) -> Result<()> {
        // Very common terms are not stored (see `stop`).
        let kept: Vec<&str> = terms.iter().copied().filter(|t| !super::stop::is_stop_term(t)).collect();
        let joined = kept.join(" ");
        tx.prepare_cached("INSERT INTO lexical (rowid, terms) VALUES (?1, ?2)")?.execute(params![doc, joined])?;
        Ok(())
    }

    fn delete(&self, tx: &Connection, doc: i64) -> Result<()> {
        tx.prepare_cached("DELETE FROM lexical WHERE rowid = ?1")?.execute([doc])?;
        Ok(())
    }

    fn doc_frequency(&self, conn: &Connection, term: &QueryTerm) -> Result<u64> {
        if term.prefix {
            let n: i64 = conn
                .prepare_cached("SELECT count(*) FROM lexical WHERE lexical MATCH ?1")?
                .query_row([match_expr(term)], |r| r.get(0))?;
            return Ok(n as u64);
        }
        let n: Option<i64> = conn
            .prepare_cached("SELECT doc FROM lexical_vocab WHERE term = ?1")?
            .query_row([&term.term], |r| r.get(0))
            .optional()?;
        Ok(n.unwrap_or(0) as u64)
    }

    fn postings(&self, conn: &Connection, term: &str, f: &mut dyn FnMut(i64) -> Result<bool>) -> Result<()> {
        let mut c = Cursor::new(match_expr(&QueryTerm { term: term.into(), prefix: false }), 0.0);
        while let Some(d) = c.current(conn)? {
            if !f(d)? {
                break;
            }
            c.advance(conn)?;
        }
        Ok(())
    }

    fn vocabulary(&self, conn: &Connection, after: &str, limit: usize) -> Result<Vec<(String, u64)>> {
        let mut s =
            conn.prepare_cached("SELECT term, doc FROM lexical_vocab WHERE term > ?1 ORDER BY term LIMIT ?2")?;
        let rows = s.query_map(params![after, limit as i64], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?.max(0) as u64))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    fn compact(&self, conn: &Connection, how: Compaction) -> Result<()> {
        match how {
            Compaction::Full => {
                conn.execute("INSERT INTO lexical (lexical) VALUES ('optimize')", [])?;
            }
            Compaction::Step { pages } => {
                // Negative: merge even when a level has fewer segments than
                // 'usermerge', so tombstones are dropped without waiting.
                conn.execute("INSERT INTO lexical (lexical, rank) VALUES ('merge', ?1)", [-(pages.max(1) as i64)])?;
            }
        }
        Ok(())
    }

    fn search(
        &self,
        conn: &Connection,
        terms: &[QueryTerm],
        mode: MatchMode,
        limit: usize,
        ctx: &mut dyn ScoringContext,
    ) -> Result<Vec<ScoredDoc>> {
        if terms.is_empty() || limit == 0 {
            return Ok(Vec::new());
        }
        let limit = limit.min(MAX_LIMIT);
        let (n_docs, total_len) = ctx.collection()?;
        if n_docs == 0 {
            return Ok(Vec::new());
        }
        let avgdl = (total_len as f64 / n_docs as f64).max(1.0);
        // Terms that are never stored cannot match; they carry almost no weight, so they are left out of
        // the ranking and out of the intersection. A query made only of them finds nothing here.
        let mut terms: Vec<&QueryTerm> =
            terms.iter().filter(|t| t.prefix || !super::stop::is_stop_term(&t.term)).collect();
        if terms.is_empty() {
            return Ok(Vec::new());
        }
        terms.sort_by(|a, b| (&a.term, a.prefix).cmp(&(&b.term, b.prefix)));
        terms.dedup();

        let mut curs = Vec::with_capacity(terms.len());
        for t in &terms {
            let df = self.doc_frequency(conn, t)?;
            if df == 0 {
                if mode == MatchMode::All {
                    return Ok(Vec::new());
                }
                continue;
            }
            curs.push(Cursor::new(match_expr(t), idf(n_docs, df)));
        }
        if curs.is_empty() {
            return Ok(Vec::new());
        }
        // Ascending by idf: the front holds the terms that become non-essential first.
        curs.sort_by(|a, b| a.idf.total_cmp(&b.idf));
        let n = curs.len();
        let mut prefix_idf = vec![0.0; n + 1];
        for i in 0..n {
            prefix_idf[i + 1] = prefix_idf[i] + curs[i].idf;
        }
        let g = |len: u32| (K1 + 1.0) / (1.0 + K1 * (1.0 - B + B * len as f64 / avgdl));
        let g_max = g(0);

        let mut heap: BinaryHeap<Entry> = BinaryHeap::with_capacity(limit + 1);
        let mut theta = f64::NEG_INFINITY;
        let mut essential_from = 0usize;

        loop {
            let full = heap.len() >= limit;
            // Next candidate document and the idf mass it has so far.
            let (d, s_idf) = match mode {
                MatchMode::Any => {
                    let mut d = None::<i64>;
                    for c in curs[essential_from..].iter_mut() {
                        if let Some(x) = c.current(conn)? {
                            d = Some(d.map_or(x, |m: i64| m.min(x)));
                        }
                    }
                    let Some(d) = d else { break };
                    let mut s = 0.0;
                    for c in curs[essential_from..].iter_mut() {
                        if c.current(conn)? == Some(d) {
                            s += c.idf;
                            c.advance(conn)?;
                        }
                    }
                    // Non-essential terms: probe only while they could matter.
                    for i in (0..essential_from).rev() {
                        if full && (s + prefix_idf[i + 1]) * g_max <= theta {
                            break;
                        }
                        if curs[i].seek(conn, d)? == Some(d) {
                            s += curs[i].idf;
                        }
                    }
                    (d, s)
                }
                MatchMode::All => {
                    // Leapfrog intersection driven by the rarest term.
                    let last = n - 1;
                    let Some(mut d) = curs[last].current(conn)? else {
                        break;
                    };
                    let mut exhausted = false;
                    'align: loop {
                        for i in 0..last {
                            match curs[i].seek(conn, d)? {
                                None => {
                                    exhausted = true;
                                    break 'align;
                                }
                                Some(x) if x > d => match curs[last].seek(conn, x)? {
                                    None => {
                                        exhausted = true;
                                        break 'align;
                                    }
                                    Some(y) => {
                                        d = y;
                                        continue 'align;
                                    }
                                },
                                Some(_) => {}
                            }
                        }
                        break;
                    }
                    if exhausted {
                        break;
                    }
                    curs[last].advance(conn)?;
                    (d, prefix_idf[n])
                }
            };
            if full && s_idf * g_max <= theta {
                continue;
            }
            probe::bump(&probe::SCORED, 1);
            let len = ctx.doc_len(d)?;
            let score = s_idf * g(len);
            if full && score <= theta {
                continue;
            }
            probe::bump(&probe::VISIBLE, 1);
            let Some(chunk_id) = ctx.visible(d)? else {
                continue;
            };
            heap.push(Entry(ScoredDoc { doc: d, chunk_id, score }));
            if heap.len() > limit {
                heap.pop();
            }
            if heap.len() >= limit {
                theta = heap.peek().unwrap().0.score;
                if mode == MatchMode::Any {
                    while essential_from < n && prefix_idf[essential_from + 1] * g_max <= theta {
                        essential_from += 1;
                    }
                    if essential_from >= n {
                        break;
                    }
                }
            }
        }
        let mut out: Vec<ScoredDoc> = heap.into_iter().map(|e| e.0).collect();
        out.sort_by(|a, b| b.score.total_cmp(&a.score).then(a.doc.cmp(&b.doc)));
        Ok(out)
    }
}
