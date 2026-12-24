//! Size accounting, for the budget of §3.7 and the node's health report.

use crate::error::Result;
use crate::store::Reader;
use std::collections::BTreeMap;

/// Bytes on disk per part of the store (pages in use, from `dbstat`), plus
/// free pages and what the index covers.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SizeReport {
    /// Part → bytes. Parts: `keyword`, `texts`, `chunks`, `files`, `doc_text`,
    /// `term_band`, `other` (meta, sources, slots, clusters, SQLite internals),
    /// and with vectors the files `vectors.b1`, `vectors.i8`, `vectors.own`,
    /// `vectors.lvl` (their full length, spare capacity included).
    pub parts: BTreeMap<String, u64>,
    /// Bytes of free pages inside the file (returned by compaction).
    pub free: u64,
    /// Size of the database file and of its WAL.
    pub file_bytes: u64,
    pub wal_bytes: u64,
    pub chunks: u64,
    pub texts: u64,
    /// Bytes of text covered by chunks (duplicates counted once per chunk).
    pub covered_text_bytes: u64,
    /// Sum of the sizes of indexed files.
    pub indexed_file_bytes: u64,
    /// Per file class (empty unless asked for with [`Reader::size_report_by_class`]).
    pub classes: BTreeMap<String, ClassSize>,
}

/// What one class of files (the caller names the classes) costs in the index.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ClassSize {
    /// Indexed files of the class.
    pub files: u64,
    /// Sum of their sizes on disk.
    pub source_bytes: u64,
    /// Their chunks, and the text those cover.
    pub chunks: u64,
    pub covered_text_bytes: u64,
    /// Stored converted text (zstd) their `doc_text` rows hold; measured, not apportioned.
    pub doc_text_bytes: u64,
    /// The chunk-proportional parts (`keyword`, `texts`, `chunks`, `term_band` and the vector
    /// files) split by the class's share of all chunks, plus `doc_text_bytes`. An estimate: a
    /// text shared by several files is counted by chunk, not once.
    pub est_index_bytes: u64,
}

/// The parts whose size follows the number of chunks, apportioned to classes by chunk share.
const CHUNK_PARTS: [&str; 4] = ["keyword", "texts", "chunks", "term_band"];

impl SizeReport {
    pub fn total(&self) -> u64 {
        self.parts.values().sum()
    }
    pub fn part(&self, name: &str) -> u64 {
        self.parts.get(name).copied().unwrap_or(0)
    }
}

impl Reader<'_> {
    /// [`size_report`](Self::size_report) plus the per-class breakdown. `classify` maps a file's
    /// relative path to a class name; the index does not know file classes itself.
    pub fn size_report_by_class(&self, classify: &dyn Fn(&str) -> String) -> Result<SizeReport> {
        let mut rep = self.size_report()?;
        let rows: Vec<(String, u64, u64, u64, u64, Option<i64>)> = self.snapshot(|c| {
            let mut s = c.prepare(
                "SELECT f.rel_path, f.size, count(c.chunk_id), coalesce(sum(c.end - c.start), 0), coalesce(max(length(d.zstd)), 0), f.doc_text \
                 FROM files f LEFT JOIN chunks c ON c.file_id = f.file_id LEFT JOIN doc_text d ON d.doc_id = f.doc_text \
                 WHERE f.status = 1 GROUP BY f.file_id",
            )?;
            let rows = s.query_map([], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?, r.get::<_, i64>(3)?, r.get::<_, i64>(4)?, r.get::<_, Option<i64>>(5)?))
            })?;
            let mut v = Vec::new();
            for r in rows {
                let (p, size, n, cov, doc, id) = r?;
                v.push((p, size.max(0) as u64, n as u64, cov as u64, doc as u64, id));
            }
            Ok(v)
        })?;
        // `acquire_doc_text` stores identical converted text once, so a stored row is counted once: its bytes
        // are split evenly over the files that reference it (the first `len % n` files take one byte more),
        // which keeps the per-class sum equal to the stored total.
        let mut sharers: std::collections::HashMap<i64, u64> = std::collections::HashMap::new();
        for (.., id) in &rows {
            if let Some(id) = id {
                *sharers.entry(*id).or_default() += 1;
            }
        }
        let mut seen: std::collections::HashMap<i64, u64> = std::collections::HashMap::new();
        for (path, size, n, cov, doc, id) in rows {
            let doc = match id {
                Some(id) => {
                    let total = sharers.get(&id).copied().unwrap_or(1).max(1);
                    let k = seen.entry(id).or_default();
                    let part = doc / total + u64::from(*k < doc % total);
                    *k += 1;
                    part
                }
                None => doc,
            };
            let e = rep.classes.entry(classify(&path)).or_default();
            e.files += 1;
            e.source_bytes += size;
            e.chunks += n;
            e.covered_text_bytes += cov;
            e.doc_text_bytes += doc;
        }
        let per_chunk: u64 = rep
            .parts
            .iter()
            .filter(|(k, _)| CHUNK_PARTS.contains(&k.as_str()) || k.starts_with("vectors."))
            .map(|(_, v)| *v)
            .sum();
        let total_chunks: u64 = rep.classes.values().map(|c| c.chunks).sum();
        for c in rep.classes.values_mut() {
            let share = if total_chunks == 0 {
                0
            } else {
                (per_chunk as u128 * c.chunks as u128 / total_chunks as u128) as u64
            };
            c.est_index_bytes = share + c.doc_text_bytes;
        }
        Ok(rep)
    }

    pub fn size_report(&self) -> Result<SizeReport> {
        let kw_prefix = self.inner.kw.table_prefix().to_string();
        self.snapshot(|c| {
            let mut owner: BTreeMap<String, String> = BTreeMap::new();
            {
                let mut s = c.prepare("SELECT name, tbl_name FROM sqlite_schema")?;
                let rows = s.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
                for r in rows {
                    let (n, t) = r?;
                    owner.insert(n, t);
                }
            }
            let mut rep = SizeReport::default();
            let mut s = c.prepare("SELECT name, sum(pgsize) FROM dbstat GROUP BY name")?;
            let rows = s.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
            for r in rows {
                let (name, bytes) = r?;
                let table = owner.get(&name).cloned().unwrap_or(name.clone());
                let part = if table.starts_with(&kw_prefix) {
                    "keyword"
                } else {
                    match table.as_str() {
                        "texts" | "chunks" | "files" | "doc_text" | "term_band" => table.as_str(),
                        _ => "other",
                    }
                };
                *rep.parts.entry(part.to_string()).or_default() += bytes as u64;
            }
            // SQLCipher answers this pragma as text ("cipher_page_size").
            let page: i64 = c.query_row("PRAGMA page_size", [], |r| {
                Ok(match r.get_ref(0)? {
                    rusqlite::types::ValueRef::Integer(i) => i,
                    rusqlite::types::ValueRef::Text(t) => {
                        std::str::from_utf8(t).ok().and_then(|s| s.trim().parse().ok()).unwrap_or(4096)
                    }
                    _ => 4096,
                })
            })?;
            let free: i64 = c.query_row("PRAGMA freelist_count", [], |r| r.get(0))?;
            rep.free = (page * free) as u64;
            let (n, cov): (i64, Option<i64>) =
                c.query_row("SELECT count(*), sum(end - start) FROM chunks", [], |r| Ok((r.get(0)?, r.get(1)?)))?;
            rep.chunks = n as u64;
            rep.covered_text_bytes = cov.unwrap_or(0) as u64;
            rep.texts = c.query_row("SELECT count(*) FROM texts", [], |r| r.get::<_, i64>(0))? as u64;
            rep.indexed_file_bytes = c
                .query_row("SELECT sum(size) FROM files WHERE status = 1", [], |r| r.get::<_, Option<i64>>(0))?
                .unwrap_or(0) as u64;
            Ok(rep)
        })
        .map(|mut rep| {
            if let Some(vs) = &self.inner.vectors {
                for (name, bytes) in vs.sizes() {
                    rep.parts.insert(name.to_string(), bytes);
                }
            }
            let p = &self.inner.path;
            rep.file_bytes = std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);
            let mut wal = p.as_os_str().to_owned();
            wal.push("-wal");
            rep.wal_bytes = std::fs::metadata(wal).map(|m| m.len()).unwrap_or(0);
            rep
        })
    }
}
