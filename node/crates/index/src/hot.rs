//! The 4-bit hot tier (RFC 0002 §3.9): full-dimension 4-bit vectors for the files that
//! queries actually hit.
//!
//! Every text keeps its sign-bit code (and the int8 tier if configured). A file that a query returns becomes a
//! *promotion candidate*: the caller re-embeds its texts in the background and hands the vectors to
//! [`Writer::hot_promote`], which stores a 192-byte (at 384 dimensions) 4-bit code per text in `vectors.i4`
//! and records the file in the `hot` table. [`Reader::vector_search`] rescoring then prefers a candidate's
//! 4-bit code over its int8 or sign-bit estimate, which recovers nearly float32 quality for the files that
//! matter at a fraction of the cost of coding everything.
//!
//! Bounds and eviction: at most [`HotTier::max_slots`](crate::HotTier) texts hold a code, a file with more
//! than [`HotTier::max_file_slots`](crate::HotTier) texts is never promoted, and promoting past the cap
//! demotes the least recently queried files first. [`Writer::hot_demote_idle`] demotes files nobody has hit
//! since a given time. A demoted file loses only its 4-bit codes; the index stays complete.
//!
//! The codes are a cache of what the embedder can recompute: they are written before the `hot` row, a crash
//! in between leaves some texts coded and the file listed as still missing some (promotion is idempotent), and a
//! slot reused by a new text is cleared when the new record is written. Texts shared by several files (dedup)
//! hold one code; demoting one file also drops it for the others, which then show it as missing again and
//! re-promote when queried. `slots` counts are therefore an upper bound.

use crate::error::{Error, Result};
use crate::ledger::FileId;
use crate::store::{Reader, Writer};
use crate::vectors::{nibble_code, VectorStore};
use crate::HotTier;
use rusqlite::{params, Connection, OptionalExtension};

/// A text of a file that has no 4-bit code yet: `chunk_id` is one chunk showing it, to read and embed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HotText {
    pub text_id: i64,
    pub chunk_id: i64,
}

/// What a promotion did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Promotion {
    /// Codes written now.
    pub coded: usize,
    /// Files demoted to stay within the cap, least recently queried first.
    pub demoted: Vec<FileId>,
}

/// A promoted file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HotFile {
    pub file_id: FileId,
    pub promoted_at: i64,
    pub hit_at: i64,
    pub slots: i64,
}

fn tier(vs: Option<&VectorStore>) -> Result<(&VectorStore, HotTier)> {
    let vs = vs.ok_or_else(|| Error::Invalid("this index has no vectors".into()))?;
    let t = vs.cfg.hot.ok_or_else(|| Error::Invalid("this index has no 4-bit hot tier".into()))?;
    Ok((vs, t))
}

fn poisoned<T>(_: T) -> Error {
    Error::VectorStore("vector lock poisoned".into())
}

/// (text_id, slot, a chunk of it) for each distinct text of a file.
fn texts_of(c: &Connection, file_id: FileId) -> Result<Vec<(i64, i64, i64)>> {
    let mut s = c.prepare_cached(
        "SELECT t.text_id, t.slot, min(c.chunk_id) FROM chunks c JOIN texts t ON t.text_id = c.text_id
         WHERE c.file_id = ?1 GROUP BY t.text_id",
    )?;
    let rows = s.query_map([file_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// (distinct texts of the file, those without a 4-bit code).
fn missing(vs: &VectorStore, c: &Connection, file_id: FileId) -> Result<(usize, Vec<HotText>)> {
    let texts = texts_of(c, file_id)?;
    let f = vs.files.read().map_err(poisoned)?;
    let out = texts
        .iter()
        .filter(|&&(id, slot, _)| (slot as usize) < f.capacity() && f.owner_of(slot as usize) == id)
        .filter(|&&(_, slot, _)| !f.nib_present(slot as usize))
        .map(|&(text_id, _, chunk_id)| HotText { text_id, chunk_id })
        .collect();
    Ok((texts.len(), out))
}

fn list(c: &Connection) -> Result<Vec<HotFile>> {
    let mut s = c.prepare_cached("SELECT file_id, promoted_at, hit_at, slots FROM hot ORDER BY hit_at, file_id")?;
    let rows = s.query_map([], |r| {
        Ok(HotFile { file_id: r.get(0)?, promoted_at: r.get(1)?, hit_at: r.get(2)?, slots: r.get(3)? })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

impl Reader<'_> {
    /// The texts of `file_id` that still need a 4-bit code, with a chunk of each to embed.
    pub fn hot_missing(&self, file_id: FileId) -> Result<Vec<HotText>> {
        let (vs, _) = tier(self.inner.vectors.as_ref())?;
        self.snapshot(|c| Ok(missing(vs, c, file_id)?.1))
    }

    /// The stored 4-bit code of a text, for tests and diagnostics.
    #[doc(hidden)]
    pub fn hot_code(&self, text_id: i64) -> Result<Option<Vec<u8>>> {
        let (vs, _) = tier(self.inner.vectors.as_ref())?;
        let slot: Option<i64> = self
            .prepare_cached("SELECT slot FROM texts WHERE text_id = ?1")?
            .query_row([text_id], |r| r.get(0))
            .optional()?;
        let Some(s) = slot.map(|s| s as usize) else { return Ok(None) };
        let f = vs.files.read().map_err(poisoned)?;
        Ok((s < f.capacity() && f.owner_of(s) == text_id).then(|| f.nib_of(s)).flatten())
    }

    /// The promoted files, least recently queried first.
    pub fn hot_files(&self) -> Result<Vec<HotFile>> {
        self.snapshot(list)
    }
}

/// Drops the 4-bit codes of `file_id` and its listing (also used when the file is deleted).
pub(crate) fn demote(vs: Option<&VectorStore>, conn: &Connection, file_id: FileId) -> Result<usize> {
    let (vs, _) = tier(vs)?;
    let mut n = 0;
    {
        let mut f = vs.files.write().map_err(poisoned)?;
        for (text_id, slot, _) in texts_of(conn, file_id)? {
            let s = slot as usize;
            if s < f.capacity() && f.owner_of(s) == text_id && f.nib_present(s) {
                f.clear_nib(s);
                n += 1;
            }
        }
        f.sync_records()?;
    }
    conn.prepare_cached("DELETE FROM hot WHERE file_id = ?1")?.execute([file_id])?;
    Ok(n)
}

impl Writer<'_> {
    /// Records that queries returned results from `file_ids` at `now` (unix seconds). Returns the files that
    /// should be promoted: live, within the size bound, and missing at least one 4-bit code. Cheap enough to
    /// call after every query.
    pub fn hot_note_queried(&self, file_ids: &[FileId], now: i64) -> Result<Vec<FileId>> {
        let (vs, t) = tier(self.inner.vectors.as_ref())?;
        let mut want = Vec::new();
        for &file_id in file_ids {
            self.conn
                .prepare_cached("UPDATE hot SET hit_at = ?2 WHERE file_id = ?1")?
                .execute(params![file_id, now])?;
            let live: Option<i64> = self
                .conn
                .prepare_cached("SELECT 1 FROM files WHERE file_id = ?1 AND status = 1")?
                .query_row([file_id], |r| r.get(0))
                .optional()?;
            if live.is_none() {
                continue;
            }
            let (total, miss) = missing(vs, &self.conn, file_id)?;
            if total <= t.max_file_slots.min(t.max_slots) && !miss.is_empty() {
                want.push(file_id);
            }
        }
        Ok(want)
    }

    /// Stores 4-bit codes for texts of `file_id` from their float vectors (`(text_id, vector)`; ids that no
    /// longer exist are skipped), lists the file as promoted at `now`, then demotes the least recently queried
    /// other files while the cap is exceeded.
    pub fn hot_promote(&self, file_id: FileId, vectors: &[(i64, Vec<f32>)], now: i64) -> Result<Promotion> {
        let (vs, t) = tier(self.inner.vectors.as_ref())?;
        let proj = vs.nib_proj.as_ref().ok_or_else(|| Error::Invalid("no 4-bit rotation".into()))?;
        let own = texts_of(&self.conn, file_id)?;
        if own.len() > t.max_file_slots.min(t.max_slots) {
            return Ok(Promotion::default());
        }
        let mut coded = 0;
        {
            let mut f = vs.files.write().map_err(poisoned)?;
            for (text_id, v) in vectors {
                let Some(&(_, slot, _)) = own.iter().find(|(id, _, _)| id == text_id) else { continue };
                let s = slot as usize;
                if s >= f.capacity() || f.owner_of(s) != *text_id {
                    continue;
                }
                if v.len() != vs.cfg.dim || v.iter().any(|x| !x.is_finite()) {
                    return Err(Error::Invalid(format!("4-bit vector of {} dimensions for text {text_id}", v.len())));
                }
                let mut y = vec![0f32; proj.dims()];
                proj.project(v, &mut y);
                let mut code = vec![0u8; vs.cfg.dim / 2];
                nibble_code(&y, &mut code);
                f.write_nib(s, *text_id, &code);
                coded += 1;
            }
            f.sync_records()?;
        }
        let (_, miss) = missing(vs, &self.conn, file_id)?;
        let slots = (own.len() - miss.len()) as i64;
        if slots > 0 {
            self.conn
                .prepare_cached(
                    "INSERT INTO hot (file_id, promoted_at, hit_at, slots) VALUES (?1, ?2, ?2, ?3)
                     ON CONFLICT (file_id) DO UPDATE SET slots = excluded.slots, hit_at = excluded.hit_at",
                )?
                .execute(params![file_id, now, slots])?;
        }
        self.hot_prune()?;
        let mut demoted = Vec::new();
        loop {
            let total: i64 = self.conn.query_row("SELECT coalesce(sum(slots), 0) FROM hot", [], |r| r.get(0))?;
            if total <= t.max_slots as i64 {
                break;
            }
            let victim: Option<FileId> = self
                .conn
                .prepare_cached("SELECT file_id FROM hot WHERE file_id <> ?1 ORDER BY hit_at, file_id LIMIT 1")?
                .query_row([file_id], |r| r.get(0))
                .optional()?;
            let Some(v) = victim else { break };
            self.hot_demote(v)?;
            demoted.push(v);
        }
        Ok(Promotion { coded, demoted })
    }

    /// Drops the 4-bit codes of `file_id` and its listing. Returns the codes dropped.
    pub fn hot_demote(&self, file_id: FileId) -> Result<usize> {
        demote(self.inner.vectors.as_ref(), &self.conn, file_id)
    }

    /// Demotes every promoted file not queried since `idle_before`. Returns them.
    pub fn hot_demote_idle(&self, idle_before: i64) -> Result<Vec<FileId>> {
        tier(self.inner.vectors.as_ref())?;
        self.hot_prune()?;
        let idle: Vec<FileId> =
            list(&self.conn)?.into_iter().filter(|f| f.hit_at < idle_before).map(|f| f.file_id).collect();
        for &f in &idle {
            self.hot_demote(f)?;
        }
        Ok(idle)
    }

    /// Forgets listings of files that no longer exist (their texts are gone or reused).
    fn hot_prune(&self) -> Result<()> {
        self.conn.execute("DELETE FROM hot WHERE file_id NOT IN (SELECT file_id FROM files)", [])?;
        Ok(())
    }
}
