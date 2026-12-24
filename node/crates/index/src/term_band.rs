//! Per-band document frequency of terms, for the routing Bloom filter (§9.3).
//!
//! The RFC asks for `term_band` counts updated in each file's transaction.
//! Decrementing a count when a chunk is deleted needs that chunk's terms, and
//! a contentless keyword index without positions cannot list a row's terms;
//! the file itself has usually changed or gone by then. Keeping the terms
//! (a forward index) costs about as much as the keyword index itself (README,
//! "term_band"), which the size budget cannot afford.
//!
//! So the exact per-band counts are derived from the keyword index, which *is*
//! updated in each file's transaction:
//!
//! - [`Reader::band_df`] answers for one term from the current snapshot.
//!   Always exact; deletions are reflected the moment they commit.
//! - [`Index::refresh_term_band`] rebuilds the `term_band` table, the
//!   projection the Bloom filter is built from, for the discriminative terms
//!   (`df <= max_df`). `meta.band_changes` counts chunk changes since the last
//!   refresh, so the caller can rebuild "when enough has changed".

use crate::error::Result;
use crate::keyword::{KeywordIndex, QueryTerm};
use crate::schema::{self, key};
use crate::store::{Index, Reader};
use rusqlite::{params, Connection};
use std::collections::BTreeMap;

fn band_df_on(conn: &Connection, kw: &dyn KeywordIndex, term: &str) -> Result<BTreeMap<u8, u64>> {
    let mut out: BTreeMap<u8, u64> = BTreeMap::new();
    let mut stmt = conn.prepare_cached("SELECT DISTINCT band FROM chunks WHERE text_id = ?1")?;
    kw.postings(conn, term, &mut |text_id| {
        let bands = stmt.query_map([text_id], |r| r.get::<_, u8>(0))?;
        for b in bands {
            *out.entry(b?).or_default() += 1;
        }
        Ok(true)
    })?;
    Ok(out)
}

/// The level range of the chunks in one band.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BandLevels {
    pub band: u8,
    pub min_level: i64,
    pub max_level: i64,
    pub chunks: i64,
}

/// What a refresh did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BandRefresh {
    pub terms: u64,
    pub rows: u64,
}

impl Reader<'_> {
    /// Number of distinct texts containing `term`, per band, as of now.
    pub fn band_df(&self, term: &str) -> Result<BTreeMap<u8, u64>> {
        let kw = self.inner.kw.clone();
        self.snapshot(|c| band_df_on(c, &*kw, term))
    }

    /// Global document frequency of a term.
    pub fn doc_frequency(&self, term: &str) -> Result<u64> {
        self.inner.kw.doc_frequency(self, &QueryTerm { term: term.into(), prefix: false })
    }

    /// Chunk changes since `term_band` was last refreshed.
    pub fn band_changes(&self) -> Result<i64> {
        Ok(schema::get_meta(self, key::BAND_CHANGES)?.unwrap_or(0))
    }

    /// Streams the per-band document frequencies of every term with global
    /// df at most `max_df` that `select` accepts, as `f(term_hash, band, df)`,
    /// from one consistent snapshot, without storing anything. This is what a
    /// Bloom filter can be built from directly; `term_band` is the same data
    /// materialised (and costs about 0.06x of the text at 100k chunks, see
    /// the README).
    pub fn scan_band_terms(
        &self,
        max_df: u64,
        select: &dyn Fn(&str) -> bool,
        mut f: impl FnMut(u64, u8, u64),
    ) -> Result<u64> {
        let tok = self.inner.tok.clone();
        self.scan_band_term_strings(max_df, select, |t, band, df| f(tok.term_hash(t), band, df))
    }

    /// Like [`Reader::scan_band_terms`], but hands `f(term, band, df)` the
    /// term string itself (the keyword index's vocabulary term), for filters
    /// keyed on the string. Same snapshot and paging.
    pub fn scan_band_term_strings(
        &self,
        max_df: u64,
        select: &dyn Fn(&str) -> bool,
        mut f: impl FnMut(&str, u8, u64),
    ) -> Result<u64> {
        let kw = self.inner.kw.clone();
        self.snapshot(|c| {
            let mut after = String::new();
            let mut n = 0;
            loop {
                let terms = kw.vocabulary(c, &after, 4096)?;
                for (term, df) in &terms {
                    if *df == 0 || *df > max_df || !select(term) {
                        continue;
                    }
                    n += 1;
                    for (band, k) in band_df_on(c, &*kw, term)? {
                        f(term, band, k);
                    }
                }
                match terms.last() {
                    Some(l) if terms.len() == 4096 => after = l.0.clone(),
                    _ => return Ok(n),
                }
            }
        })
    }

    /// Every file that has chunks, with the lowest band among its chunks: a
    /// file name belongs to that band only, never to a lower one.
    pub fn file_names_by_band(&self, mut f: impl FnMut(&str, u8)) -> Result<()> {
        self.snapshot(|c| {
            let mut s = c.prepare(
                "SELECT f.rel_path, min(c.band) FROM files f JOIN chunks c USING (file_id)
                 GROUP BY f.file_id ORDER BY f.file_id",
            )?;
            let mut rows = s.query([])?;
            while let Some(r) = rows.next()? {
                f(&r.get::<_, String>(0)?, r.get(1)?);
            }
            Ok(())
        })
    }

    /// `(changes, removed)` since the routing filters were last rebuilt:
    /// chunks added plus removed, and chunks removed.
    pub fn filter_counters(&self) -> Result<(i64, i64)> {
        Ok((
            schema::get_meta(self, key::FILTER_CHANGES)?.unwrap_or(0),
            schema::get_meta(self, key::FILTER_REMOVED)?.unwrap_or(0),
        ))
    }

    /// Per band that has chunks: its lowest and highest chunk level and its
    /// chunk count, from one snapshot.
    pub fn band_levels(&self) -> Result<Vec<BandLevels>> {
        self.snapshot(|c| {
            let mut s =
                c.prepare("SELECT band, min(level), max(level), count(*) FROM chunks GROUP BY band ORDER BY band")?;
            let rows = s.query_map([], |r| {
                Ok(BandLevels { band: r.get(0)?, min_level: r.get(1)?, max_level: r.get(2)?, chunks: r.get(3)? })
            })?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    /// Chunks in the index.
    pub fn chunk_total(&self) -> Result<i64> {
        Ok(self.query_row("SELECT count(*) FROM chunks", [], |r| r.get(0))?)
    }

    /// Calls `f(term_hash, band, df)` for every row of the projection.
    pub fn term_band_rows(&self, mut f: impl FnMut(u64, u8, u64)) -> Result<()> {
        let mut s = self.prepare("SELECT term_hash, band, df FROM term_band")?;
        let mut rows = s.query([])?;
        while let Some(r) = rows.next()? {
            f(r.get::<_, i64>(0)? as u64, r.get(1)?, r.get::<_, i64>(2)? as u64);
        }
        Ok(())
    }
}

impl Index {
    /// Subtracts the filter counters a builder saw when it started, so
    /// changes made while it ran are kept.
    pub fn consume_filter_counters(&self, changes: i64, removed: i64) -> Result<()> {
        self.writer().transaction(|t| {
            schema::add_meta(t.conn(), key::FILTER_CHANGES, -changes)?;
            schema::add_meta(t.conn(), key::FILTER_REMOVED, -removed)
        })
    }

    /// Rebuilds `term_band` from the keyword index for terms with global
    /// document frequency at most `max_df` that `select` accepts. Works in
    /// batches of `batch` terms, each its own short write transaction (the
    /// writer is released in between, so ingestion interleaves), into a side
    /// table that replaces `term_band` atomically at the end. Queries are
    /// never blocked. Run one refresh at a time.
    pub fn refresh_term_band(&self, max_df: u64, batch: usize, select: &dyn Fn(&str) -> bool) -> Result<BandRefresh> {
        let tok = self.inner.tok.clone();
        let kw = self.inner.kw.clone();
        let start_changes: i64 =
            self.writer().transaction(|t| schema::get_meta(t.conn(), key::BAND_CHANGES))?.unwrap_or(0);
        self.writer().transaction(|t| {
            t.conn().execute_batch(
                "DROP TABLE IF EXISTS term_band_next;
                 CREATE TABLE term_band_next (term_hash INTEGER NOT NULL, band INTEGER NOT NULL, df INTEGER NOT NULL,
                                              PRIMARY KEY (term_hash, band)) WITHOUT ROWID;",
            )?;
            Ok(())
        })?;
        let mut stats = BandRefresh::default();
        let mut after = String::new();
        loop {
            let (last, done) = self.writer().transaction(|t| {
                let c = t.conn();
                let terms = kw.vocabulary(c, &after, batch)?;
                let mut ins = c.prepare_cached(
                    "INSERT OR REPLACE INTO term_band_next (term_hash, band, df) VALUES (?1, ?2, ?3)",
                )?;
                let mut local = BandRefresh::default();
                for (term, df) in &terms {
                    if *df == 0 || *df > max_df || !select(term) {
                        continue;
                    }
                    local.terms += 1;
                    let h = tok.term_hash(term) as i64;
                    for (band, n) in band_df_on(c, &*kw, term)? {
                        ins.execute(params![h, band, n as i64])?;
                        local.rows += 1;
                    }
                }
                stats.terms += local.terms;
                stats.rows += local.rows;
                Ok((terms.last().map(|t| t.0.clone()), terms.len() < batch))
            })?;
            match last {
                Some(l) => after = l,
                None => break,
            }
            if done {
                break;
            }
        }
        self.writer().transaction(|t| {
            let c = t.conn();
            c.execute_batch("DROP TABLE term_band; ALTER TABLE term_band_next RENAME TO term_band;")?;
            schema::add_meta(c, key::BAND_CHANGES, -start_changes)?;
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0);
            schema::set_meta(c, key::BAND_REFRESHED_AT, now)?;
            Ok(())
        })?;
        Ok(stats)
    }
}
