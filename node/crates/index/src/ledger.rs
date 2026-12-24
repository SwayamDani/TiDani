//! The ledger (RFC 0002 §5.3) and reconciliation (§5.4).
//!
//! `files` holds one row per discovered file with its outcome. Reconciliation
//! compares a directory listing with the ledger by size and mtime only and
//! never reads file contents. It is a streaming merge of two sorted sequences
//! (the listing and the `(source_id, rel_path)` index), so its memory does not
//! depend on how many files there are.

use crate::error::{Error, Result};
use crate::hash::ContentHash;
use crate::store::Reader;
use crate::write::FileStat;
use rusqlite::{params, OptionalExtension, Row};

pub type FileId = i64;
pub type SourceId = i64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(i64)]
pub enum Status {
    Indexed = 1,
    /// Not indexed on purpose; `reason` says why (unsupported, too_large,
    /// ignored, binary, no_text_layer, encrypted, …).
    Skipped = 2,
    /// The converter or the store failed; `reason` holds the error.
    Failed = 3,
    /// Indexed, but a read found the file no longer matches; awaiting re-index.
    Stale = 4,
}

impl Status {
    fn from_i64(v: i64) -> Result<Status> {
        Ok(match v {
            1 => Status::Indexed,
            2 => Status::Skipped,
            3 => Status::Failed,
            4 => Status::Stale,
            _ => return Err(Error::Invalid(format!("unknown status {v}"))),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileRecord {
    pub file_id: FileId,
    pub source_id: SourceId,
    pub rel_path: String,
    pub stat: FileStat,
    pub content_hash: Option<ContentHash>,
    pub converter: Option<String>,
    pub converter_version: Option<String>,
    pub status: Status,
    pub reason: Option<String>,
    pub level: i64,
    pub indexed_at: Option<i64>,
}

const FILE_COLS: &str = "file_id, source_id, rel_path, size, mtime_ns, content_hash, \
    (SELECT name FROM converters WHERE converter_id = converter), \
    (SELECT version FROM converters WHERE converter_id = converter), status, reason, level, indexed_at";

fn file_row(r: &Row<'_>) -> rusqlite::Result<(FileRecord, i64)> {
    let hash: Option<Vec<u8>> = r.get(5)?;
    Ok((
        FileRecord {
            file_id: r.get(0)?,
            source_id: r.get(1)?,
            rel_path: r.get(2)?,
            stat: FileStat { size: r.get::<_, i64>(3)? as u64, mtime_ns: r.get(4)? },
            content_hash: hash.and_then(|h| h.try_into().ok()),
            converter: r.get(6)?,
            converter_version: r.get(7)?,
            status: Status::Indexed, // replaced by the caller from column 8
            reason: r.get(9)?,
            level: r.get(10)?,
            indexed_at: r.get(11)?,
        },
        r.get(8)?,
    ))
}

fn finish(row: (FileRecord, i64)) -> Result<FileRecord> {
    let (mut f, s) = row;
    f.status = Status::from_i64(s)?;
    Ok(f)
}

/// Counts per status.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LedgerCounts {
    pub indexed: u64,
    pub skipped: u64,
    pub failed: u64,
    pub stale: u64,
}

/// One entry of a directory listing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    pub rel_path: String,
    pub stat: FileStat,
}

/// What reconciliation found for one path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    /// Not in the ledger.
    New {
        rel_path: String,
        stat: FileStat,
    },
    /// In the ledger with another size or mtime, or marked stale. The caller
    /// reads it, compares the content hash, and re-indexes if needed.
    Changed {
        file_id: FileId,
        rel_path: String,
        stat: FileStat,
    },
    Unchanged {
        file_id: FileId,
    },
    /// In the ledger, not in the listing.
    Gone {
        file_id: FileId,
        rel_path: String,
    },
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReconcileSummary {
    pub new: u64,
    pub changed: u64,
    pub unchanged: u64,
    pub gone: u64,
}

impl Reader<'_> {
    pub fn ledger_counts(&self) -> Result<LedgerCounts> {
        let mut out = LedgerCounts::default();
        let mut s = self.prepare_cached("SELECT status, count(*) FROM files GROUP BY status")?;
        let rows = s.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)? as u64)))?;
        for r in rows {
            let (st, n) = r?;
            match Status::from_i64(st)? {
                Status::Indexed => out.indexed = n,
                Status::Skipped => out.skipped = n,
                Status::Failed => out.failed = n,
                Status::Stale => out.stale = n,
            }
        }
        Ok(out)
    }

    /// A page of the ledger in `file_id` order, optionally of one status.
    /// Pass the last `file_id` of the previous page as `after` (0 to start).
    pub fn ledger_page(&self, status: Option<Status>, after: FileId, limit: usize) -> Result<Vec<FileRecord>> {
        let sql = match status {
            Some(_) => {
                format!("SELECT {FILE_COLS} FROM files WHERE status = ?1 AND file_id > ?2 ORDER BY file_id LIMIT ?3")
            }
            None => {
                format!("SELECT {FILE_COLS} FROM files WHERE ?1 IS NULL AND file_id > ?2 ORDER BY file_id LIMIT ?3")
            }
        };
        let mut s = self.prepare_cached(&sql)?;
        let rows = s.query_map(params![status.map(|s| s as i64), after, limit as i64], file_row)?;
        rows.map(|r| finish(r?)).collect()
    }

    pub fn file(&self, file_id: FileId) -> Result<Option<FileRecord>> {
        let mut s = self.prepare_cached(&format!("SELECT {FILE_COLS} FROM files WHERE file_id = ?1"))?;
        s.query_row([file_id], file_row).optional()?.map(finish).transpose()
    }

    pub fn file_by_path(&self, source_id: SourceId, rel_path: &str) -> Result<Option<FileRecord>> {
        let mut s =
            self.prepare_cached(&format!("SELECT {FILE_COLS} FROM files WHERE source_id = ?1 AND rel_path = ?2"))?;
        s.query_row(params![source_id, rel_path], file_row).optional()?.map(finish).transpose()
    }

    /// Ledger rows whose content hash is `hash`: how a new path is recognised
    /// as a move of a known file, so it can be renamed instead of re-indexed.
    pub fn files_with_content(&self, hash: &ContentHash) -> Result<Vec<FileRecord>> {
        let mut s = self.prepare_cached(&format!(
            "SELECT {FILE_COLS} FROM files WHERE substr(content_hash, 1, 8) = substr(?1, 1, 8) AND content_hash = ?1"
        ))?;
        let rows = s.query_map([&hash[..]], file_row)?;
        rows.map(|r| finish(r?)).collect()
    }

    pub fn source_id(&self, root: &str) -> Result<Option<SourceId>> {
        Ok(self
            .prepare_cached("SELECT source_id FROM sources WHERE root = ?1")?
            .query_row([root], |r| r.get(0))
            .optional()?)
    }

    pub fn source_root(&self, source_id: SourceId) -> Result<Option<String>> {
        Ok(self
            .prepare_cached("SELECT root FROM sources WHERE source_id = ?1")?
            .query_row([source_id], |r| r.get(0))
            .optional()?)
    }

    /// Compares a listing of one source root with the ledger.
    ///
    /// `listing` must be sorted by `rel_path` in byte order (Rust's `str`
    /// order, which is also SQLite's) without duplicates; otherwise
    /// [`Error::Invalid`] is returned. `f` is called once per path, in order.
    /// No file is opened.
    pub fn reconcile<I>(&self, source_id: SourceId, listing: I, mut f: impl FnMut(Change)) -> Result<ReconcileSummary>
    where
        I: IntoIterator<Item = Listed>,
    {
        self.snapshot(|c| {
            let mut sum = ReconcileSummary::default();
            let mut stmt = c.prepare(
                "SELECT file_id, rel_path, size, mtime_ns, status FROM files WHERE source_id = ?1 ORDER BY rel_path",
            )?;
            let mut rows = stmt.query([source_id])?;
            let next_row = |rows: &mut rusqlite::Rows<'_>| -> Result<Option<(FileId, String, FileStat, i64)>> {
                Ok(match rows.next()? {
                    Some(r) => Some((
                        r.get(0)?,
                        r.get(1)?,
                        FileStat { size: r.get::<_, i64>(2)? as u64, mtime_ns: r.get(3)? },
                        r.get(4)?,
                    )),
                    None => None,
                })
            };
            let mut led = next_row(&mut rows)?;
            let mut prev: Option<String> = None;
            for item in listing {
                if let Some(p) = &prev {
                    if item.rel_path.as_str() <= p.as_str() {
                        return Err(Error::Invalid(format!(
                            "listing not sorted or has duplicates at {:?}",
                            item.rel_path
                        )));
                    }
                }
                // Ledger rows before this path are gone from disk.
                while let Some((id, path, _, _)) = &led {
                    if path.as_str() >= item.rel_path.as_str() {
                        break;
                    }
                    sum.gone += 1;
                    f(Change::Gone { file_id: *id, rel_path: path.clone() });
                    led = next_row(&mut rows)?;
                }
                match &led {
                    Some((id, path, stat, status)) if *path == item.rel_path => {
                        if *stat == item.stat && *status != Status::Stale as i64 {
                            sum.unchanged += 1;
                            f(Change::Unchanged { file_id: *id });
                        } else {
                            sum.changed += 1;
                            f(Change::Changed { file_id: *id, rel_path: item.rel_path.clone(), stat: item.stat });
                        }
                        led = next_row(&mut rows)?;
                    }
                    _ => {
                        sum.new += 1;
                        f(Change::New { rel_path: item.rel_path.clone(), stat: item.stat });
                    }
                }
                prev = Some(item.rel_path);
            }
            while let Some((id, path, _, _)) = led {
                sum.gone += 1;
                f(Change::Gone { file_id: id, rel_path: path });
                led = next_row(&mut rows)?;
            }
            Ok(sum)
        })
    }
}
