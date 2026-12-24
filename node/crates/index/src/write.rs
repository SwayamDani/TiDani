//! Writes: one transaction per file (RFC 0002 §2.1, §5.4).
//!
//! Replacing a file's content adds its new chunks, then removes the old ones,
//! inside a single SQLite transaction that also updates the ledger row, the
//! keyword index, the text reference counts, the vector slot allocator and the
//! BM25 statistics. A crash at any point leaves the old state or the new one;
//! SQLite's journal decides which, and there is no second store to disagree.
//!
//! Tokenising and hashing happen in [`Index::prepare`], outside the writer
//! lock, so the lock is held only for the database work.

use crate::error::{Error, Result};
use crate::hash::ContentHash;
use crate::ledger::{FileId, SourceId, Status};
use crate::schema::{self, key};
use crate::store::{Index, Inner, Writer};
use crate::vectors::{self, failpoint, Pending, VectorCodes, VectorStore};
use rusqlite::{params, Connection, OptionalExtension};
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::Ordering;

/// Size and modification time as the file system reports them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileStat {
    pub size: u64,
    pub mtime_ns: i64,
}

/// One chunk of a file, as byte offsets into the file's text.
#[derive(Debug, Clone)]
pub struct ChunkSpec {
    pub start: usize,
    pub end: usize,
    /// Structural unit (page, slide, sheet, heading, symbol); 0 = none.
    pub unit_kind: u8,
    pub unit_ref: Option<String>,
    /// Clearance level of the chunk; a caller sees chunks at or below theirs.
    pub level: i64,
    /// Clearance band (routing, §9); chosen by the caller's banding rule.
    pub band: u8,
}

/// The new content of one file.
#[derive(Debug, Clone)]
pub struct FileUpdate {
    pub source_id: SourceId,
    /// Path relative to the source root, `/`-separated.
    pub rel_path: String,
    pub stat: FileStat,
    /// BLAKE3 of the file's bytes ([`crate::content_hash`]).
    pub content_hash: ContentHash,
    pub converter: String,
    pub converter_version: String,
    /// Level of the file as a whole (ledger; chunks carry their own).
    pub level: i64,
    /// `true` when the chunk offsets point into converted text that must be
    /// stored (PDF, Office, any file that is not plain UTF-8), `false` when
    /// they point into the file's own bytes (plain UTF-8 text and code).
    pub store_text: bool,
    pub chunks: Vec<ChunkSpec>,
}

pub(crate) struct PreparedChunk {
    pub(crate) spec: ChunkSpec,
    pub(crate) hash: i64,
    pub(crate) len: u32,
    /// Distinct terms, sorted.
    pub(crate) terms: Vec<String>,
}

/// A [`FileUpdate`] with its chunks hashed and tokenised, ready to apply.
pub struct PreparedFile {
    pub(crate) update: FileUpdate,
    pub(crate) chunks: Vec<PreparedChunk>,
    pub(crate) stored: Option<(ContentHash, Vec<u8>)>,
    /// Vector codes per chunk, where the caller supplied them.
    pub(crate) codes: Vec<Option<VectorCodes>>,
}

/// zstd level of stored converted text: written once, read rarely, and the largest part of an index of documents (SWA-25).
const DOC_TEXT_ZSTD_LEVEL: i32 = 19;

impl PreparedFile {
    pub fn update(&self) -> &FileUpdate {
        &self.update
    }

    /// Per chunk, in order: its band, its level and its distinct terms,
    /// sorted. The terms are the index's own (the tokenizer's folded output,
    /// filtered by `valid_term`), so a caller can add them to a term filter
    /// after [`Writer::index_file`] succeeds.
    pub fn chunk_terms(&self) -> impl Iterator<Item = (u8, i64, &[String])> + '_ {
        self.chunks.iter().map(|c| (c.spec.band, c.spec.level, c.terms.as_slice()))
    }

    /// Attaches pre-quantised codes to chunk `chunk` (see
    /// [`Index::encode_vector`]). Chunks with the same text share them.
    pub fn set_codes(&mut self, chunk: usize, codes: VectorCodes) -> Result<()> {
        let slot = self.codes.get_mut(chunk).ok_or_else(|| Error::Invalid(format!("no chunk {chunk}")))?;
        *slot = Some(codes);
        Ok(())
    }
}

/// What happened to a file that was not indexed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Skipped(String),
    Failed(String),
}

impl Index {
    /// Hashes and tokenises `update`'s chunks against `text` (the file's text,
    /// or its converted text when `store_text` is set). Needs no lock.
    pub fn prepare(&self, update: FileUpdate, text: &str) -> Result<PreparedFile> {
        let inner = &self.inner;
        let mut chunks = Vec::with_capacity(update.chunks.len());
        for spec in &update.chunks {
            if spec.start > spec.end
                || spec.end > text.len()
                || !text.is_char_boundary(spec.start)
                || !text.is_char_boundary(spec.end)
            {
                return Err(Error::Invalid(format!(
                    "chunk {}..{} is not a char range of a {}-byte text",
                    spec.start,
                    spec.end,
                    text.len()
                )));
            }
            let t = &text[spec.start..spec.end];
            let mut terms: Vec<String> = Vec::new();
            let mut len = 0u32;
            inner.tok.tokenize(t, &mut |term| {
                if crate::tokenize::valid_term(term) {
                    len += 1;
                    terms.push(term.to_owned());
                }
            });
            terms.sort_unstable();
            terms.dedup();
            chunks.push(PreparedChunk { spec: spec.clone(), hash: inner.hasher.hash(t), len, terms });
        }
        let stored = if update.store_text {
            let h = crate::hash::content_hash(text.as_bytes());
            Some((h, zstd::bulk::compress(text.as_bytes(), DOC_TEXT_ZSTD_LEVEL)?))
        } else {
            None
        };
        let n = chunks.len();
        Ok(PreparedFile { update, chunks, stored, codes: vec![None; n] })
    }

    /// Quantises a float vector of the index's model into its stored codes.
    /// Needs no lock.
    pub fn encode_vector(&self, v: &[f32]) -> Result<VectorCodes> {
        self.vector_store()?.encode(v)
    }

    /// Encodes `v` and attaches it to chunk `chunk` of `p`.
    pub fn attach_vector(&self, p: &mut PreparedFile, chunk: usize, v: &[f32]) -> Result<()> {
        let c = self.encode_vector(v)?;
        p.set_codes(chunk, c)
    }

    /// Chunks of `p` whose text the index does not hold yet (the first chunk
    /// of each such text), as of now: the vectors the caller must embed. A
    /// text can disappear before `p` is written; `index_file` then fails
    /// with [`Error::MissingVector`] and the caller embeds that chunk too.
    pub fn chunks_needing_vectors(&self, p: &PreparedFile) -> Result<Vec<usize>> {
        let r = self.reader()?;
        let mut seen = std::collections::HashSet::new();
        let mut out = Vec::new();
        let mut s = r.prepare_cached("SELECT 1 FROM texts WHERE hash = ?1")?;
        for (i, ch) in p.chunks.iter().enumerate() {
            if seen.insert(ch.hash) && s.query_row([ch.hash], |_| Ok(())).optional()?.is_none() {
                out.push(i);
            }
        }
        Ok(out)
    }

    fn vector_store(&self) -> Result<&VectorStore> {
        self.inner.vectors.as_ref().ok_or_else(|| Error::Invalid("this index has no vectors".into()))
    }
}

/// Longest a commit waits for running reads when truncating an oversized
/// WAL; new reads wait at most this long too.
const WAL_TRUNCATE_WAIT_MS: u64 = 250;
/// Least time between two such attempts.
const WAL_TRUNCATE_EVERY_MS: u64 = 1000;

fn now_secs() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// Write operations available inside a transaction. Every method is
/// all-or-nothing together with the rest of the transaction.
pub struct Tx<'c> {
    conn: &'c Connection,
    inner: &'c Inner,
    pending: RefCell<Pending>,
}

impl Tx<'_> {
    pub fn conn(&self) -> &Connection {
        self.conn
    }

    /// Returns the id of the source root `root`, adding it if new.
    pub fn source(&self, root: &str) -> Result<SourceId> {
        let c = self.conn;
        if let Some(id) = c
            .prepare_cached("SELECT source_id FROM sources WHERE root = ?1")?
            .query_row([root], |r| r.get(0))
            .optional()?
        {
            return Ok(id);
        }
        c.execute("INSERT INTO sources (root) VALUES (?1)", [root])?;
        Ok(c.last_insert_rowid())
    }

    /// The id of a converter name and version, adding the pair if new.
    fn converter(&self, name: &str, version: &str) -> Result<i64> {
        let c = self.conn;
        if let Some(id) = c
            .prepare_cached("SELECT converter_id FROM converters WHERE name = ?1 AND version = ?2")?
            .query_row([name, version], |r| r.get(0))
            .optional()?
        {
            return Ok(id);
        }
        c.execute("INSERT INTO converters (name, version) VALUES (?1, ?2)", [name, version])?;
        Ok(c.last_insert_rowid())
    }

    fn file_id(&self, source_id: SourceId, rel_path: &str) -> Result<Option<FileId>> {
        Ok(self
            .conn
            .prepare_cached("SELECT file_id FROM files WHERE source_id = ?1 AND rel_path = ?2")?
            .query_row(params![source_id, rel_path], |r| r.get(0))
            .optional()?)
    }

    fn alloc_slot(&self) -> Result<i64> {
        let c = self.conn;
        if let Some(slot) = c
            .prepare_cached("SELECT slot FROM free_slots ORDER BY slot LIMIT 1")?
            .query_row([], |r| r.get::<_, i64>(0))
            .optional()?
        {
            c.prepare_cached("DELETE FROM free_slots WHERE slot = ?1")?.execute([slot])?;
            return Ok(slot);
        }
        let next: i64 = schema::get_meta(c, key::NEXT_SLOT)?.unwrap_or(0);
        schema::set_meta(c, key::NEXT_SLOT, next + 1)?;
        Ok(next)
    }

    /// Takes a reference on the text for a chunk, inserting it (postings,
    /// slot, vector record) if new. `codes` supplies the vector of a new
    /// text when the index has vectors.
    fn acquire_text(
        &self,
        ch: &PreparedChunk,
        codes: Option<&VectorCodes>,
        ordinal: usize,
        stats: &mut (i64, i64),
    ) -> Result<i64> {
        let c = self.conn;
        let vs = self.inner.vectors.as_ref();
        if let Some((id, slot)) = c
            .prepare_cached("UPDATE texts SET refs = refs + 1 WHERE hash = ?1 RETURNING text_id, slot")?
            .query_row([ch.hash], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))
            .optional()?
        {
            if let Some(vs) = vs {
                let bits = vs.bits_of(slot as usize)?;
                let mut p = self.pending.borrow_mut();
                vectors::count_chunk(c, &mut p, ch.spec.band, &bits, 1)?;
                p.touched.insert(id);
            }
            return Ok(id);
        }
        let codes = match vs {
            Some(vs) => {
                let codes = codes.ok_or(Error::MissingVector { chunk: ordinal })?;
                vs.check_codes(codes)?;
                Some(codes)
            }
            None => None,
        };
        let slot = self.alloc_slot()?;
        let reserved = match vs {
            Some(vs) => {
                let next: i64 = c.query_row(
                    "SELECT coalesce((SELECT seq FROM sqlite_sequence WHERE name = 'texts'), 0) + 1",
                    [],
                    |r| r.get(0),
                )?;
                vs.alloc_text_id(next)?
            }
            None => None,
        };
        let id: i64 = c
            .prepare_cached(
                "INSERT INTO texts (text_id, hash, refs, len, slot) VALUES (?1, ?2, 1, ?3, ?4) RETURNING text_id",
            )?
            .query_row(params![reserved, ch.hash, ch.len, slot], |r| r.get(0))?;
        let terms: Vec<&str> = ch.terms.iter().map(String::as_str).collect();
        self.inner.kw.insert(c, id, &terms)?;
        if let (Some(vs), Some(codes)) = (vs, codes) {
            vs.write_record(slot as usize, id, codes)?;
            let mut p = self.pending.borrow_mut();
            p.written.push((slot, id));
            p.touched.insert(id);
            vectors::count_chunk(c, &mut p, ch.spec.band, &codes.bits, 1)?;
        }
        stats.0 += 1;
        stats.1 += ch.len as i64;
        Ok(id)
    }

    /// Drops a chunk's reference (the chunk was in `band`); the last one
    /// removes the postings and frees the slot at the end of the transaction.
    fn release_text(&self, text_id: i64, band: u8, stats: &mut (i64, i64)) -> Result<()> {
        let c = self.conn;
        let (refs, len, slot): (i64, i64, i64) = c
            .prepare_cached("UPDATE texts SET refs = refs - 1 WHERE text_id = ?1 RETURNING refs, len, slot")?
            .query_row([text_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        if let Some(vs) = self.inner.vectors.as_ref() {
            // The slot is not reused before this transaction commits, so its
            // record is still this text's.
            let bits = vs.bits_of(slot as usize)?;
            let mut p = self.pending.borrow_mut();
            vectors::count_chunk(c, &mut p, band, &bits, -1)?;
            if refs > 0 {
                p.touched.insert(text_id);
            }
        }
        if refs <= 0 {
            c.prepare_cached("DELETE FROM texts WHERE text_id = ?1")?.execute([text_id])?;
            self.inner.kw.delete(c, text_id)?;
            // Joins free_slots when the transaction ends (see `finish`): a
            // slot freed here must not be reused before the commit.
            self.pending.borrow_mut().freed.push(slot);
            stats.0 -= 1;
            stats.1 -= len;
        }
        Ok(())
    }

    /// Ends the transaction's work: freed slots join `free_slots`, the new
    /// lowest levels and the cluster sums are computed, and new vector
    /// records are made durable. Runs inside the transaction, before COMMIT.
    fn finish(&self) -> Result<()> {
        let c = self.conn;
        let mut p = self.pending.borrow_mut();
        for &slot in &p.freed {
            c.prepare_cached("INSERT INTO free_slots (slot) VALUES (?1)")?.execute([slot])?;
        }
        if let Some(vs) = self.inner.vectors.as_ref() {
            vectors::compute_levels(c, &mut p)?;
            vectors::flush_clusters(c, &p, vs.cfg.dim)?;
            if !p.written.is_empty() {
                failpoint::hit(failpoint::RECORDS_WRITTEN);
                vs.sync_records()?;
            }
        }
        Ok(())
    }

    fn acquire_doc_text(&self, hash: &ContentHash, zstd: &[u8]) -> Result<i64> {
        let c = self.conn;
        if let Some(id) = c
            .prepare_cached("UPDATE doc_text SET refs = refs + 1 WHERE hash = ?1 RETURNING doc_id")?
            .query_row([&hash[..]], |r| r.get(0))
            .optional()?
        {
            return Ok(id);
        }
        Ok(c.prepare_cached("INSERT INTO doc_text (hash, refs, zstd) VALUES (?1, 1, ?2) RETURNING doc_id")?
            .query_row(params![&hash[..], zstd], |r| r.get(0))?)
    }

    fn release_doc_text(&self, doc_id: Option<i64>) -> Result<()> {
        if let Some(id) = doc_id {
            let c = self.conn;
            let refs: i64 = c
                .prepare_cached("UPDATE doc_text SET refs = refs - 1 WHERE doc_id = ?1 RETURNING refs")?
                .query_row([id], |r| r.get(0))?;
            if refs <= 0 {
                c.prepare_cached("DELETE FROM doc_text WHERE doc_id = ?1")?.execute([id])?;
            }
        }
        Ok(())
    }

    /// Removes every chunk of `file_id` (postings, slots and stored text
    /// included). Returns the number of chunks removed.
    fn clear_chunks(&self, file_id: FileId, stats: &mut (i64, i64)) -> Result<i64> {
        let c = self.conn;
        let old: Vec<(i64, i64, u8)> = c
            .prepare_cached("SELECT chunk_id, text_id, band FROM chunks WHERE file_id = ?1")?
            .query_map([file_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?;
        for (chunk_id, text_id, band) in &old {
            c.prepare_cached("DELETE FROM chunks WHERE chunk_id = ?1")?.execute([chunk_id])?;
            self.release_text(*text_id, *band, stats)?;
        }
        let doc: Option<i64> = c
            .prepare_cached("SELECT doc_text FROM files WHERE file_id = ?1")?
            .query_row([file_id], |r| r.get(0))
            .optional()?
            .flatten();
        self.release_doc_text(doc)?;
        Ok(old.len() as i64)
    }

    fn finish_stats(&self, stats: (i64, i64), added: i64, removed: i64) -> Result<()> {
        schema::add_meta(self.conn, key::LEX_DOCS, stats.0)?;
        schema::add_meta(self.conn, key::LEX_LEN, stats.1)?;
        schema::add_meta(self.conn, key::BAND_CHANGES, added + removed)?;
        schema::add_meta(self.conn, key::FILTER_CHANGES, added + removed)?;
        schema::add_meta(self.conn, key::FILTER_REMOVED, removed)?;
        Ok(())
    }

    /// Replaces the content of a file (or adds it) and marks it indexed.
    pub fn index_file(&self, p: &PreparedFile) -> Result<FileId> {
        let c = self.conn;
        let u = &p.update;
        let existing = self.file_id(u.source_id, &u.rel_path)?;
        let file_id = match existing {
            Some(id) => id,
            None => c
                .prepare_cached(
                    "INSERT INTO files (source_id, rel_path, size, mtime_ns, status, level) VALUES (?1, ?2, 0, 0, ?3, 0) RETURNING file_id",
                )?
                .query_row(params![u.source_id, u.rel_path, Status::Indexed as i64], |r| r.get(0))?,
        };
        let mut stats = (0i64, 0i64);
        // Old chunks of the file, removed after the new ones take their
        // references so unchanged texts never drop to zero and back.
        let old: Vec<(i64, i64, u8)> = c
            .prepare_cached("SELECT chunk_id, text_id, band FROM chunks WHERE file_id = ?1")?
            .query_map([file_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let old_doc: Option<i64> =
            c.prepare_cached("SELECT doc_text FROM files WHERE file_id = ?1")?.query_row([file_id], |r| r.get(0))?;
        let new_doc = match &p.stored {
            Some((h, z)) => Some(self.acquire_doc_text(h, z)?),
            None => None,
        };
        // Codes by text: any chunk of the file with the same text may carry them.
        let mut by_hash: HashMap<i64, &VectorCodes> = HashMap::new();
        for (ch, codes) in p.chunks.iter().zip(&p.codes) {
            if let Some(codes) = codes {
                by_hash.entry(ch.hash).or_insert(codes);
            }
        }
        for (ordinal, ch) in p.chunks.iter().enumerate() {
            let text_id = self.acquire_text(ch, by_hash.get(&ch.hash).copied(), ordinal, &mut stats)?;
            c.prepare_cached(
                "INSERT INTO chunks (file_id, ordinal, start, end, unit_kind, unit_ref, level, band, text_id)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            )?
            .execute(params![
                file_id,
                ordinal as i64,
                ch.spec.start as i64,
                ch.spec.end as i64,
                ch.spec.unit_kind,
                ch.spec.unit_ref,
                ch.spec.level,
                ch.spec.band,
                text_id
            ])?;
        }
        for (chunk_id, text_id, band) in &old {
            c.prepare_cached("DELETE FROM chunks WHERE chunk_id = ?1")?.execute([chunk_id])?;
            self.release_text(*text_id, *band, &mut stats)?;
        }
        self.release_doc_text(old_doc)?;
        let converter_id = self.converter(&u.converter, &u.converter_version)?;
        c.prepare_cached(
            "UPDATE files SET size = ?2, mtime_ns = ?3, content_hash = ?4, converter = ?5,
                 status = ?6, reason = NULL, level = ?7, indexed_at = ?8, doc_text = ?9
             WHERE file_id = ?1",
        )?
        .execute(params![
            file_id,
            u.stat.size as i64,
            u.stat.mtime_ns,
            &u.content_hash[..],
            converter_id,
            Status::Indexed as i64,
            u.level,
            now_secs(),
            new_doc
        ])?;
        self.finish_stats(stats, p.chunks.len() as i64, old.len() as i64)?;
        Ok(file_id)
    }

    /// Records that a file was looked at and not indexed. Any chunks it had
    /// are removed: its content changed, so they no longer describe it.
    pub fn record_outcome(
        &self,
        source_id: SourceId,
        rel_path: &str,
        stat: FileStat,
        content_hash: Option<&ContentHash>,
        outcome: &Outcome,
    ) -> Result<FileId> {
        let c = self.conn;
        let (status, reason) = match outcome {
            Outcome::Skipped(r) => (Status::Skipped, r),
            Outcome::Failed(r) => (Status::Failed, r),
        };
        let mut stats = (0, 0);
        let file_id = match self.file_id(source_id, rel_path)? {
            Some(id) => {
                let n = self.clear_chunks(id, &mut stats)?;
                self.finish_stats(stats, 0, n)?;
                id
            }
            None => c
                .prepare_cached(
                    "INSERT INTO files (source_id, rel_path, size, mtime_ns, status, level) VALUES (?1, ?2, 0, 0, ?3, 0) RETURNING file_id",
                )?
                .query_row(params![source_id, rel_path, status as i64], |r| r.get(0))?,
        };
        c.prepare_cached(
            "UPDATE files SET size = ?2, mtime_ns = ?3, content_hash = ?4, status = ?5, reason = ?6,
                 indexed_at = ?7, doc_text = NULL, converter = NULL
             WHERE file_id = ?1",
        )?
        .execute(params![
            file_id,
            stat.size as i64,
            stat.mtime_ns,
            content_hash.map(|h| &h[..]),
            status as i64,
            reason,
            now_secs()
        ])?;
        Ok(file_id)
    }

    /// Removes a file and everything derived from it from the index and the
    /// ledger. Returns `false` if there was no such file.
    pub fn delete_file(&self, file_id: FileId) -> Result<bool> {
        let mut stats = (0, 0);
        let exists = self
            .conn
            .prepare_cached("SELECT 1 FROM files WHERE file_id = ?1")?
            .query_row([file_id], |_| Ok(()))
            .optional()?
            .is_some();
        if !exists {
            return Ok(false);
        }
        // Deduplicated texts share one 4-bit code. Drop the file's codes with its listing before the chunks go:
        // otherwise a text another file still uses would keep a code that no `hot` row counts, and slot
        // accounting (and idle demotion) could not see it. Those files re-promote when they are queried.
        if self.inner.vectors.as_ref().is_some_and(|v| v.cfg.hot.is_some()) {
            crate::hot::demote(self.inner.vectors.as_ref(), self.conn, file_id)?;
        }
        let n = self.clear_chunks(file_id, &mut stats)?;
        self.conn.prepare_cached("DELETE FROM files WHERE file_id = ?1")?.execute([file_id])?;
        self.finish_stats(stats, 0, n)?;
        Ok(true)
    }

    /// Moves a file to a new path (same content, no re-indexing). A file
    /// already at the target path is deleted first, as an atomic save over it
    /// would have done on disk.
    pub fn rename_file(&self, file_id: FileId, source_id: SourceId, rel_path: &str) -> Result<()> {
        if let Some(other) = self.file_id(source_id, rel_path)? {
            if other == file_id {
                return Ok(());
            }
            self.delete_file(other)?;
        }
        let n = self
            .conn
            .prepare_cached("UPDATE files SET source_id = ?2, rel_path = ?3 WHERE file_id = ?1")?
            .execute(params![file_id, source_id, rel_path])?;
        if n == 0 {
            return Err(Error::NotFound("file"));
        }
        Ok(())
    }

    /// Notes that a file on disk no longer matches its chunks (found at read
    /// time). Reconciliation reports it as changed until it is re-indexed.
    pub fn mark_stale(&self, file_id: FileId) -> Result<()> {
        self.conn
            .prepare_cached("UPDATE files SET status = ?2 WHERE file_id = ?1 AND status = ?3")?
            .execute(params![file_id, Status::Stale as i64, Status::Indexed as i64])?;
        Ok(())
    }
}

impl Writer<'_> {
    /// Runs `f` in one write transaction: everything it does commits together
    /// or not at all. Use it to batch several files during a bulk ingest;
    /// each file is still all-or-nothing.
    pub fn transaction<T>(&mut self, f: impl FnOnce(&Tx<'_>) -> Result<T>) -> Result<T> {
        let conn: &Connection = &self.conn;
        conn.execute_batch("BEGIN IMMEDIATE")?;
        let tx = Tx { conn, inner: self.inner, pending: RefCell::new(Pending::default()) };
        let vs = self.inner.vectors.as_ref();
        let discard = |p: &Pending| {
            if let Some(vs) = vs {
                vs.discard(p);
            }
        };
        let commit = |conn: &Connection| {
            if let Some(vs) = vs {
                // From here until the levels are applied, an exit is not clean.
                vs.unapplied.store(true, Ordering::SeqCst);
                failpoint::hit(failpoint::BEFORE_COMMIT);
            }
            conn.execute_batch("COMMIT")
        };
        match f(&tx).and_then(|v| tx.finish().map(|()| v)) {
            Ok(v) => match commit(conn) {
                Ok(()) => {
                    if let Some(vs) = vs {
                        failpoint::hit(failpoint::AFTER_COMMIT);
                        let high: i64 = schema::get_meta(conn, key::NEXT_SLOT)?.unwrap_or(0);
                        vs.apply(&tx.pending.borrow(), high as usize)?;
                        vs.unapplied.store(false, Ordering::SeqCst);
                    }
                    self.inner.kw.after_commit()?;
                    let now_ms = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_millis() as u64)
                        .unwrap_or(0);
                    let last = self.inner.last_truncate_ms.load(std::sync::atomic::Ordering::Relaxed);
                    if now_ms.saturating_sub(last) >= WAL_TRUNCATE_EVERY_MS
                        && self.inner.wal_bytes() > self.inner.opts.wal_truncate_bytes
                    {
                        self.inner.last_truncate_ms.store(now_ms, std::sync::atomic::Ordering::Relaxed);
                        // Passive checkpoints cannot reset a WAL that some
                        // reader always uses. Pause new reads, wait for the
                        // running ones (bounded), truncate, resume.
                        conn.busy_timeout(std::time::Duration::from_millis(WAL_TRUNCATE_WAIT_MS))?;
                        let r = self
                            .inner
                            .with_reads_paused(|| conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(())));
                        conn.busy_timeout(std::time::Duration::from_secs(10))?;
                        r?;
                    }
                    Ok(v)
                }
                Err(e) => {
                    let _ = conn.execute_batch("ROLLBACK");
                    self.inner.kw.after_rollback();
                    discard(&tx.pending.borrow());
                    if let Some(vs) = vs {
                        vs.unapplied.store(false, Ordering::SeqCst);
                    }
                    Err(e.into())
                }
            },
            Err(e) => {
                if !conn.is_autocommit() {
                    let _ = conn.execute_batch("ROLLBACK");
                }
                self.inner.kw.after_rollback();
                discard(&tx.pending.borrow());
                Err(e)
            }
        }
    }

    pub fn source(&mut self, root: &str) -> Result<SourceId> {
        self.transaction(|t| t.source(root))
    }

    /// Replaces (or adds) one file in its own transaction.
    pub fn index_file(&mut self, p: &PreparedFile) -> Result<FileId> {
        self.transaction(|t| t.index_file(p))
    }

    pub fn record_outcome(
        &mut self,
        source_id: SourceId,
        rel_path: &str,
        stat: FileStat,
        content_hash: Option<&ContentHash>,
        outcome: &Outcome,
    ) -> Result<FileId> {
        self.transaction(|t| t.record_outcome(source_id, rel_path, stat, content_hash, outcome))
    }

    pub fn delete_file(&mut self, file_id: FileId) -> Result<bool> {
        self.transaction(|t| t.delete_file(file_id))
    }

    pub fn rename_file(&mut self, file_id: FileId, source_id: SourceId, rel_path: &str) -> Result<()> {
        self.transaction(|t| t.rename_file(file_id, source_id, rel_path))
    }

    pub fn mark_stale(&mut self, file_id: FileId) -> Result<()> {
        self.transaction(|t| t.mark_stale(file_id))
    }

    /// Rewrites the whole database (SQLite `VACUUM`): defragments tables left
    /// half-empty by mass deletion, which [`Writer::compact`] does not. Costs
    /// time and temporary disk proportional to the database; readers keep
    /// working on their snapshots. Rare maintenance, not routine.
    pub fn vacuum(&mut self) -> Result<()> {
        let conn: &Connection = &self.conn;
        conn.execute_batch("VACUUM")?;
        conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))?;
        Ok(())
    }

    /// Copies the WAL into the database and truncates it.
    pub fn checkpoint(&mut self) -> Result<()> {
        let conn: &Connection = &self.conn;
        conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))?;
        Ok(())
    }

    /// Returns the write-ahead log to zero bytes now, whatever its size.
    /// Passive checkpoints copy the log into the database but leave the file
    /// at its high-water mark (up to `journal_size_limit`), so after a burst
    /// of writes the node calls this once it is idle. New reads are held for
    /// at most `WAL_TRUNCATE_WAIT_MS` while running ones finish; the vector
    /// files need no flush here because they are synced before every commit.
    /// Returns `Ok(false)` when readers kept the log from being truncated
    /// (the data is safe; try again later), `Ok(true)` when it was truncated.
    pub fn settle(&mut self) -> Result<bool> {
        let conn: &Connection = &self.conn;
        conn.busy_timeout(std::time::Duration::from_millis(WAL_TRUNCATE_WAIT_MS))?;
        let r = self
            .inner
            .with_reads_paused(|| conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get::<_, i64>(0)));
        conn.busy_timeout(std::time::Duration::from_secs(10))?;
        match r {
            Ok(busy) => Ok(busy == 0),
            Err(rusqlite::Error::SqliteFailure(e, _)) if e.code == rusqlite::ErrorCode::DatabaseBusy => Ok(false),
            Err(e) => Err(e.into()),
        }
    }

    /// Reclaims space left by deletions: merges keyword-index segments (which
    /// drops tombstones), then returns free pages to the file system and
    /// truncates the WAL. `Step` is bounded work for the governor; `Full`
    /// rewrites the keyword index and costs time proportional to its size.
    pub fn compact(&mut self, how: crate::keyword::Compaction) -> Result<()> {
        self.transaction(|t| self_kw(t).compact(t.conn, how))?;
        let conn: &Connection = &self.conn;
        let pages: i64 = conn.query_row("PRAGMA freelist_count", [], |r| r.get(0))?;
        if pages > 0 {
            // Frees one page per step: run it to completion (execute_batch
            // would step once and free a single page).
            let mut stmt = conn.prepare("PRAGMA incremental_vacuum")?;
            let mut rows = stmt.query([])?;
            while rows.next()?.is_some() {}
        }
        conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))?;
        Ok(())
    }
}

fn self_kw<'a>(t: &'a Tx<'_>) -> &'a dyn crate::keyword::KeywordIndex {
    &*t.inner.kw
}
