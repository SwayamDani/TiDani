//! Queries and reads: keyword search with the level filter inside the
//! ranking, phrase search verified against text the caller supplies, and
//! chunk locations that carry what is needed to refuse a stale read (§3.4).

use crate::error::{Error, Result};
use crate::hash::ContentHash;
use crate::keyword::{MatchMode, QueryTerm, ScoredDoc, ScoringContext};
use crate::ledger::{FileId, SourceId};
use crate::schema::{self, key};
use crate::store::{Inner, Reader};
use crate::write::FileStat;
use rusqlite::{params, Connection, OptionalExtension};
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

/// A keyword hit: a distinct text, the chunk the caller may see it through
/// (the oldest visible one when the text occurs in several files), and its
/// BM25 score (unnormalised; higher is better).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct KeywordHit {
    pub chunk_id: i64,
    pub text_id: i64,
    pub score: f64,
}

impl From<ScoredDoc> for KeywordHit {
    fn from(d: ScoredDoc) -> Self {
        KeywordHit { chunk_id: d.chunk_id, text_id: d.doc, score: d.score }
    }
}

/// Where a chunk's text lives and what the file looked like when it was
/// indexed. Text read from this location must be checked with
/// [`Reader::verify`] before it is served ([`Reader::read_chunk`] does both).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChunkLocation {
    pub chunk_id: i64,
    pub file_id: FileId,
    pub source_id: SourceId,
    pub source_root: String,
    pub rel_path: String,
    /// Byte range in the file (plain UTF-8 files) or in the stored converted
    /// text (`stored_text`).
    pub start: usize,
    pub end: usize,
    pub unit_kind: u8,
    pub unit_ref: Option<String>,
    pub level: i64,
    /// The file as indexed.
    pub indexed_stat: FileStat,
    pub indexed_hash: Option<ContentHash>,
    pub stored_text: bool,
    text_hash: i64,
}

/// Outcome of a verified read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadOutcome {
    Text(String),
    /// The file changed since it was indexed (stat or text mismatch) or is
    /// missing. Nothing is served; the caller should queue a re-examination.
    Stale {
        file_id: FileId,
    },
    /// No such chunk, or it is above the caller's level.
    NotFound,
}

/// How file contents are reached (the real file system by default; tests
/// and sandboxes can substitute their own).
pub trait SourceReader {
    fn stat(&self, root: &str, rel_path: &str) -> std::io::Result<FileStat>;
    fn read_range(&self, root: &str, rel_path: &str, start: usize, end: usize) -> std::io::Result<Vec<u8>>;
}

/// Reads from the local file system.
pub struct FsSource;

/// Size and mtime of a file as the store records them.
pub fn stat_path(path: &Path) -> std::io::Result<FileStat> {
    let m = std::fs::metadata(path)?;
    let mtime_ns = m.modified()?.duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as i64).unwrap_or(0);
    Ok(FileStat { size: m.len(), mtime_ns })
}

impl SourceReader for FsSource {
    fn stat(&self, root: &str, rel_path: &str) -> std::io::Result<FileStat> {
        stat_path(&Path::new(root).join(rel_path))
    }
    fn read_range(&self, root: &str, rel_path: &str, start: usize, end: usize) -> std::io::Result<Vec<u8>> {
        let mut f = std::fs::File::open(Path::new(root).join(rel_path))?;
        f.seek(SeekFrom::Start(start as u64))?;
        let mut buf = vec![0; end - start];
        f.read_exact(&mut buf)?;
        Ok(buf)
    }
}

struct Ctx<'c> {
    conn: &'c Connection,
    max_level: i64,
}

impl ScoringContext for Ctx<'_> {
    fn collection(&mut self) -> Result<(u64, u64)> {
        let n: i64 = schema::get_meta(self.conn, key::LEX_DOCS)?.unwrap_or(0);
        let l: i64 = schema::get_meta(self.conn, key::LEX_LEN)?.unwrap_or(0);
        Ok((n.max(0) as u64, l.max(0) as u64))
    }
    fn doc_len(&mut self, doc: i64) -> Result<u32> {
        Ok(self
            .conn
            .prepare_cached("SELECT len FROM texts WHERE text_id = ?1")?
            .query_row([doc], |r| r.get(0))
            .optional()?
            .unwrap_or(0))
    }
    fn visible(&mut self, doc: i64) -> Result<Option<i64>> {
        Ok(self
            .conn
            .prepare_cached("SELECT min(chunk_id) FROM chunks WHERE text_id = ?1 AND level <= ?2")?
            .query_row(params![doc, self.max_level], |r| r.get(0))?)
    }
}

/// Result of a phrase search.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PhraseResult {
    pub hits: Vec<KeywordHit>,
    /// Candidates whose text could not be read or no longer matched the index.
    pub stale: Vec<FileId>,
    /// Candidates that contained every word but not the phrase.
    pub rejected: usize,
    /// More candidates existed than were examined.
    pub truncated: bool,
}

/// Does the term sequence `hay` contain `needle` contiguously?
fn contains_seq(hay: &[String], needle: &[String]) -> bool {
    needle.is_empty() || hay.windows(needle.len()).any(|w| w == needle)
}

impl Reader<'_> {
    fn inner(&self) -> &Inner {
        self.inner
    }

    /// Splits a query into terms with the index's tokenizer. A trailing `*`
    /// on a word makes its last term a prefix term.
    pub fn query_terms(&self, query: &str) -> Vec<QueryTerm> {
        let mut out = Vec::new();
        for word in query.split_whitespace() {
            let (w, prefix) = match word.strip_suffix('*') {
                Some(w) => (w, true),
                None => (word, false),
            };
            let start = out.len();
            self.inner().tok.tokenize(w, &mut |t| {
                if crate::tokenize::valid_term(t) {
                    out.push(QueryTerm { term: t.to_owned(), prefix: false });
                }
            });
            if prefix && out.len() > start {
                out.last_mut().unwrap().prefix = true;
            }
        }
        out
    }

    /// Whether any chunk is visible at `max_level`. A keyword search whose
    /// results are all above the caller's level can never fill its top-k, so
    /// it scores (and checks the level of) every posting of every term; at
    /// 300k chunks that took over a second (SWA-21). Callers ask this once
    /// and skip those searches when nothing could be returned.
    pub fn any_visible(&self, max_level: i64) -> Result<bool> {
        self.snapshot(|c| {
            Ok(c.prepare_cached("SELECT EXISTS (SELECT 1 FROM chunks WHERE level <= ?1)")?
                .query_row(params![max_level], |r| r.get(0))?)
        })
    }

    /// Top `limit` texts for `query` (any term may match), visible at
    /// `max_level`, ranked by BM25.
    pub fn keyword_search(&self, query: &str, max_level: i64, limit: usize) -> Result<Vec<KeywordHit>> {
        let terms = self.query_terms(query);
        self.search_terms(&terms, MatchMode::Any, max_level, limit)
    }

    pub fn search_terms(
        &self,
        terms: &[QueryTerm],
        mode: MatchMode,
        max_level: i64,
        limit: usize,
    ) -> Result<Vec<KeywordHit>> {
        let kw = self.inner().kw.clone();
        self.snapshot(|c| {
            let mut ctx = Ctx { conn: c, max_level };
            Ok(kw.search(c, terms, mode, limit, &mut ctx)?.into_iter().map(KeywordHit::from).collect())
        })
    }

    /// The keyword collection's size: number of texts and the sum of their
    /// lengths in terms, the `N` and average length that BM25 ranks with.
    /// Callers that normalise BM25 scores (by the idf mass of a query, for
    /// example) need the same `N` the ranking used.
    pub fn keyword_collection(&self) -> Result<(u64, u64)> {
        self.snapshot(|c| {
            let mut ctx = Ctx { conn: c, max_level: 0 };
            ctx.collection()
        })
    }

    /// Phrase search in two steps (§3.2): the index finds texts containing
    /// every word, then each candidate's text, obtained from `fetch`, is
    /// verified against the index and checked for the words in sequence.
    /// At most `max_candidates` candidates are examined, best first.
    pub fn phrase_search(
        &self,
        phrase: &str,
        max_level: i64,
        limit: usize,
        max_candidates: usize,
        fetch: &mut dyn FnMut(&ChunkLocation) -> Option<String>,
    ) -> Result<PhraseResult> {
        let mut words: Vec<String> = Vec::new();
        self.inner().tok.tokenize(phrase, &mut |t| {
            if crate::tokenize::valid_term(t) {
                words.push(t.to_owned())
            }
        });
        if words.is_empty() {
            return Ok(PhraseResult::default());
        }
        let terms: Vec<QueryTerm> = words.iter().map(|w| QueryTerm { term: w.clone(), prefix: false }).collect();
        let cands = if words.iter().all(|w| crate::keyword::stop::is_stop_term(w)) {
            // Stop words are not stored, so the index cannot narrow this phrase down. Examine the first
            // `max_candidates` visible texts instead (a bounded scan, verified below like any candidate);
            // `truncated` then says honestly that later texts were not looked at.
            self.scan_candidates(max_level, max_candidates)?
        } else {
            self.search_terms(&terms, MatchMode::All, max_level, max_candidates)?
        };
        let mut res = PhraseResult { truncated: cands.len() >= max_candidates, ..Default::default() };
        for hit in cands {
            if res.hits.len() >= limit {
                break;
            }
            let Some(loc) = self.chunk_location(hit.chunk_id, max_level)? else {
                continue;
            };
            let text = fetch(&loc);
            match text {
                Some(t) if self.verify(&loc, &t) => {
                    let mut seq = Vec::new();
                    self.inner().tok.tokenize(&t, &mut |x| {
                        if crate::tokenize::valid_term(x) {
                            seq.push(x.to_owned())
                        }
                    });
                    if contains_seq(&seq, &words) {
                        res.hits.push(hit);
                    } else {
                        res.rejected += 1;
                    }
                }
                _ => res.stale.push(loc.file_id),
            }
        }
        Ok(res)
    }

    /// The first `limit` visible texts in chunk order, as unscored candidates for a phrase the keyword index
    /// cannot narrow down.
    fn scan_candidates(&self, max_level: i64, limit: usize) -> Result<Vec<KeywordHit>> {
        let mut s = self.prepare_cached(
            "SELECT min(chunk_id), text_id FROM chunks WHERE level <= ?1 GROUP BY text_id ORDER BY 1 LIMIT ?2",
        )?;
        let rows = s.query_map(params![max_level, limit as i64], |r| {
            Ok(KeywordHit { chunk_id: r.get(0)?, text_id: r.get(1)?, score: 0.0 })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Is `text` exactly what was indexed at `loc`?
    pub fn verify(&self, loc: &ChunkLocation, text: &str) -> bool {
        self.inner().hasher.hash(text) == loc.text_hash
    }

    /// Where chunk `chunk_id` lives, if it exists at or below `max_level`.
    pub fn chunk_location(&self, chunk_id: i64, max_level: i64) -> Result<Option<ChunkLocation>> {
        let mut s = self.prepare_cached(
            "SELECT c.file_id, f.source_id, s.root, f.rel_path, c.start, c.end, c.unit_kind, c.unit_ref, c.level,
                    f.size, f.mtime_ns, f.content_hash, f.doc_text IS NOT NULL, t.hash
             FROM chunks c JOIN files f ON f.file_id = c.file_id JOIN sources s ON s.source_id = f.source_id
                  JOIN texts t ON t.text_id = c.text_id
             WHERE c.chunk_id = ?1 AND c.level <= ?2",
        )?;
        Ok(s.query_row(params![chunk_id, max_level], |r| {
            let hash: Option<Vec<u8>> = r.get(11)?;
            Ok(ChunkLocation {
                chunk_id,
                file_id: r.get(0)?,
                source_id: r.get(1)?,
                source_root: r.get(2)?,
                rel_path: r.get(3)?,
                start: r.get::<_, i64>(4)? as usize,
                end: r.get::<_, i64>(5)? as usize,
                unit_kind: r.get(6)?,
                unit_ref: r.get(7)?,
                level: r.get(8)?,
                indexed_stat: FileStat { size: r.get::<_, i64>(9)? as u64, mtime_ns: r.get(10)? },
                indexed_hash: hash.and_then(|h| h.try_into().ok()),
                stored_text: r.get(12)?,
                text_hash: r.get(13)?,
            })
        })
        .optional()?)
    }

    /// All visible chunks that share a text (the same passage in several files).
    pub fn chunks_of_text(&self, text_id: i64, max_level: i64) -> Result<Vec<i64>> {
        let mut s =
            self.prepare_cached("SELECT chunk_id FROM chunks WHERE text_id = ?1 AND level <= ?2 ORDER BY chunk_id")?;
        let rows = s.query_map(params![text_id, max_level], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Converted text stored for a file, decompressed.
    pub fn stored_text(&self, file_id: FileId) -> Result<Option<String>> {
        let z: Option<Vec<u8>> = self
            .prepare_cached("SELECT d.zstd FROM files f JOIN doc_text d ON d.doc_id = f.doc_text WHERE f.file_id = ?1")?
            .query_row([file_id], |r| r.get(0))
            .optional()?;
        match z {
            None => Ok(None),
            Some(z) => {
                let bytes = zstd::stream::decode_all(&z[..])?;
                String::from_utf8(bytes).map(Some).map_err(|_| Error::Invalid("stored text is not UTF-8".into()))
            }
        }
    }

    /// Reads a chunk's text and refuses to return it unless the source still
    /// matches the index: the file's size and mtime must equal the ledger's,
    /// and the text read must hash to the indexed text. Converted documents
    /// are read from the stored text, after the same stat check on the file.
    pub fn read_chunk(&self, chunk_id: i64, max_level: i64, src: &dyn SourceReader) -> Result<ReadOutcome> {
        let Some(loc) = self.chunk_location(chunk_id, max_level)? else {
            return Ok(ReadOutcome::NotFound);
        };
        let stale = ReadOutcome::Stale { file_id: loc.file_id };
        match src.stat(&loc.source_root, &loc.rel_path) {
            Ok(st) if st == loc.indexed_stat => {}
            _ => return Ok(stale),
        }
        let text = if loc.stored_text {
            match self.stored_text(loc.file_id)? {
                Some(t) => t.get(loc.start..loc.end).map(str::to_owned),
                None => None,
            }
        } else {
            src.read_range(&loc.source_root, &loc.rel_path, loc.start, loc.end)
                .ok()
                .and_then(|b| String::from_utf8(b).ok())
        };
        Ok(match text {
            Some(t) if self.verify(&loc, &t) => ReadOutcome::Text(t),
            _ => stale,
        })
    }
}
