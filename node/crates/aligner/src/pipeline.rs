//! One file, start to finish (RFC 0002 §5): stat → compare with the ledger → admission →
//! route by format (convert worker for documents and non-UTF-8 text, the code crate for code,
//! ingest's parsers for text and Markdown, the tabular store for spreadsheets and delimited
//! files, which also become text chunks) → chunk at the model's token budget → embed the new
//! texts → `index_file` in one transaction. Every path ends in a ledger state with a reason,
//! or is removed from the ledger when it no longer exists.
//!
//! Runs inside a governor job: the caller passes the job's context, checked between batches.

use std::path::Path;
use std::sync::Arc;

use governor::{Interrupt, JobContext};
use index::{content_hash, stat_path, ChunkSpec, FileStat, FileUpdate, Outcome, SourceId, Status};
use ingest::admission::TextEncoding;
use ingest::chunker::{Budgets, Chunker, ChunkerConfig};
use ingest::document::{self, Covering, Element, Format};
use ingest::tokens::{EmbedderCounter, TokenCounter};
use ingest::FileClass;

use crate::levels::{to_index, FileLevels};
use crate::node::{pad, Node};
use crate::paths::key_of;
use crate::sources::Source;

/// What happened to a path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Done {
    /// Ledger and stat agree; nothing done.
    Unchanged,
    /// Indexed with this many chunks.
    Indexed {
        /// Chunks written.
        chunks: usize,
        /// Of which needed a new vector.
        embedded: usize,
    },
    /// Recorded as skipped or failed.
    Recorded(Outcome),
    /// The path no longer exists (or is now ignored); its ledger row was removed.
    Removed,
    /// Nothing exists at the path and the ledger has nothing for it.
    Absent,
    /// The job was cancelled before its transaction.
    Cancelled,
}

/// A failure that stops a file's processing; recorded as `failed` with this reason.
#[derive(Debug)]
pub struct Failure(pub String);

impl From<index::Error> for Failure {
    fn from(e: index::Error) -> Self {
        Failure(format!("index: {e}"))
    }
}

impl From<ingest::Error> for Failure {
    fn from(e: ingest::Error) -> Self {
        Failure(format!("chunker: {e}"))
    }
}

/// Settings for one file's processing.
#[derive(Debug, Clone, Copy)]
pub struct Params {
    /// Threads for the ingest embedder (loaded on first use).
    pub embed_threads: usize,
    /// Texts per forward pass.
    pub embed_batch: usize,
    /// Re-index even when the ledger says the file is unchanged.
    pub force: bool,
    /// The file is a staged copy deleted after this job (a Google Drive file): the text is
    /// always stored in the index, a new path is never taken for a move, and tabular rows are
    /// always copied into the store.
    pub transient: bool,
}

impl Default for Params {
    fn default() -> Self {
        Params { embed_threads: 1, embed_batch: 8, force: false, transient: false }
    }
}

/// The band of a level (routing, §9): the level's tier, A to G, with H and above in one band,
/// so a node has at most 8 bands (the frames' limit).
pub fn band_of(level: i64) -> u8 {
    (level / 27).clamp(0, 7) as u8
}

/// The level score range a band covers.
pub fn band_range(band: u8) -> (i64, i64) {
    let lo = i64::from(band) * 27;
    let hi = if band >= 7 { 701 } else { lo + 26 };
    (lo, hi)
}

const TABULAR_EXTENSIONS: &[&str] =
    &["csv", "tsv", "tab", "json", "jsonl", "ndjson", "xlsx", "xlsm", "xls", "xlsb", "ods", "parquet"];
/// Binary container formats read by the tabular store and the spreadsheet converter.
const BINARY_CONTAINERS: &[&str] = &["xlsx", "xlsm", "xls", "xlsb", "ods", "parquet"];
/// Tabular files whose text also goes through a converter for search.
const TABULAR_TEXT_VIA_CONVERTER: &[&str] = &["csv", "tsv", "tab", "xlsx", "xlsm", "xls", "xlsb", "ods"];

fn extension(rel: &str) -> String {
    Path::new(rel).extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase()
}

/// Whether the tabular store takes this file.
pub fn is_tabular(rel: &str) -> bool {
    TABULAR_EXTENSIONS.contains(&extension(rel).as_str())
}

fn interrupted(i: Interrupt) -> Result<Done, Failure> {
    match i {
        Interrupt::Cancelled => Ok(Done::Cancelled),
        Interrupt::TimedOut { limit } => Err(Failure(format!("timeout after {}s", limit.as_secs()))),
        Interrupt::TooLarge { .. } => Err(Failure("too_large".into())),
    }
}

/// The text a file is chunked from, and how.
struct Text {
    text: String,
    /// Elements from a converter (`None`: parse `text` with `format`).
    elements: Option<Vec<Element>>,
    format: Format,
    /// Offsets point into the file's own bytes (plain UTF-8); else the converted text is stored.
    is_source: bool,
    converter: String,
    converter_version: String,
}

/// Removes `rel` from the ledger (and the tabular store); `Removed` if anything was there.
pub fn remove(node: &Node, sid: SourceId, rel: &str) -> Result<Done, Failure> {
    let existing = node.index.reader()?.file_by_path(sid, rel)?;
    if let Some(t) = &node.tabular {
        let _ = t.remove(sid, rel);
    }
    match existing {
        Some(f) => {
            node.index.writer().delete_file(f.file_id)?;
            Ok(Done::Removed)
        }
        None => Ok(Done::Absent),
    }
}

/// Re-examines `rel` under `source` (index source `sid`) and brings the index in line with it.
pub fn examine(
    node: &Node,
    ctx: &mut JobContext,
    source: &Source,
    sid: SourceId,
    rel: &str,
    p: Params,
) -> Result<Done, Failure> {
    let root = source.root();
    let abs = root.join(rel);
    if node.ignore.is_ignored(rel, false) || source.only_file().is_some_and(|only| only != rel) {
        return remove(node, sid, rel);
    }
    let stat = match std::fs::symlink_metadata(&abs) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return remove(node, sid, rel),
        Err(e) => {
            return record(node, sid, rel, FileStat { size: 0, mtime_ns: 0 }, None, Outcome::Failed(format!("io: {e}")))
        }
        Ok(m) if m.is_dir() => return Ok(Done::Absent),
        Ok(m) if m.file_type().is_symlink() => {
            return record(node, sid, rel, FileStat { size: 0, mtime_ns: 0 }, None, Outcome::Skipped("symlink".into()))
        }
        Ok(_) => match stat_path(&abs) {
            Ok(s) => s,
            Err(e) => {
                return record(
                    node,
                    sid,
                    rel,
                    FileStat { size: 0, mtime_ns: 0 },
                    None,
                    Outcome::Failed(format!("io: {e}")),
                )
            }
        },
    };
    let levels = node.rules.for_file(&key_of(&abs));
    let lowest = to_index(levels.lowest());
    let mut existing = node.index.reader()?.file_by_path(sid, rel)?;
    let mut p = p;
    if existing.is_none() && !p.transient {
        // A new path whose content a ledger row holds under a path that no longer exists is a
        // rename or move: keep its chunks, postings and vectors (RFC §5.4).
        if let Some(from) = moved_from(node, sid, &root, &abs, stat)? {
            if node.index.writer().rename_file(from.file_id, sid, rel).is_ok() {
                if let Some(t) = &node.tabular {
                    if t.remove(sid, &from.rel_path).unwrap_or(false) {
                        p.force = true; // its tables are re-read under the new name
                    }
                }
                existing = node.index.reader()?.file_by_path(sid, rel)?;
            }
        }
    }
    if !p.force {
        if let Some(f) = &existing {
            let level_ok = f.status != Status::Indexed || (f.level == lowest && levels.ranges.is_empty());
            if f.stat == stat && f.status != Status::Stale && level_ok {
                return Ok(Done::Unchanged);
            }
        }
    }
    if let Err(i) = ctx.check() {
        return interrupted(i);
    }
    let admitted = match node.admission.check_shared_file(&root, Path::new(rel)) {
        Err(e) => return record(node, sid, rel, stat, None, Outcome::Failed(format!("io: {e}"))),
        // Spreadsheets and Parquet are binary containers with readers of their own; ingest's
        // classes count them as text data, so its content sniff would refuse them.
        Ok(Err(ingest::admission::Refusal::Binary { .. })) if BINARY_CONTAINERS.contains(&extension(rel).as_str()) => {
            ingest::admission::Admitted { class: FileClass::Data, encoding: TextEncoding::Utf8 }
        }
        Ok(Err(refusal)) => {
            let reason = match refusal {
                ingest::admission::Refusal::Unsupported { class: FileClass::Image } => "no_text_layer".to_string(),
                r => r.reason().to_string(),
            };
            return record(node, sid, rel, stat, None, Outcome::Skipped(reason));
        }
        Ok(Ok(a)) => a,
    };
    if let Err(i) = ctx.reserve(stat.size) {
        return interrupted(i);
    }
    let bytes = match std::fs::read(&abs) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return remove(node, sid, rel),
        Err(e) => return record(node, sid, rel, stat, None, Outcome::Failed(format!("io: {e}"))),
    };
    let hash = content_hash(&bytes);
    let ext = extension(rel);

    // The tabular store first: its tables follow the file in their own transaction.
    let mut tabular_note: Option<String> = None;
    if is_tabular(rel) {
        if let Some(t) = &node.tabular {
            let file = tabular::store::SourceFile {
                source_id: sid,
                rel_path: rel,
                path: &abs,
                level: to_index(levels.strictest()),
            };
            let ingested = if p.transient { t.ingest_copied(&file) } else { t.ingest(&file) };
            match ingested {
                Ok(report) => {
                    if let tabular::store::FileStatus::Failed(why) | tabular::store::FileStatus::Skipped(why) =
                        report.status
                    {
                        tabular_note = Some(why);
                    }
                }
                Err(e) => tabular_note = Some(e.to_string()),
            }
        }
    }
    if let Err(i) = ctx.check() {
        return interrupted(i);
    }

    let class = admitted.class;
    let needs_converter = class == FileClass::Document
        || admitted.encoding != TextEncoding::Utf8
        || TABULAR_TEXT_VIA_CONVERTER.contains(&ext.as_str())
        || std::str::from_utf8(&bytes).is_err();
    let text = if ext == "parquet" {
        // Only the tabular store reads Parquet; there is no text to search.
        Text {
            text: String::new(),
            elements: Some(Vec::new()),
            format: Format::PlainText,
            is_source: false,
            converter: "tabular".into(),
            converter_version: env!("CARGO_PKG_VERSION").into(),
        }
    } else if needs_converter {
        drop(bytes);
        match convert(node, &abs) {
            Ok(t) => t,
            // A worker killed by the node's own shutdown says nothing about the file.
            Err(Outcome::Failed(_)) if node.stopping.load(std::sync::atomic::Ordering::SeqCst) => {
                return Ok(Done::Cancelled)
            }
            Err(outcome) => return record(node, sid, rel, stat, Some(&hash), outcome),
        }
    } else {
        let text = String::from_utf8(bytes).map_err(|_| Failure("not UTF-8".into()))?;
        let format = Format::for_path(Path::new(rel));
        let converter = match (&format, class) {
            (_, FileClass::Code) => "code",
            (Format::Markdown, _) => "markdown",
            (_, FileClass::Unknown) => "generic_text",
            _ => "text",
        };
        Text {
            text,
            elements: None,
            format,
            is_source: true,
            converter: converter.into(),
            converter_version: env!("CARGO_PKG_VERSION").into(),
        }
    };
    if let Err(i) = ctx.check() {
        return interrupted(i);
    }

    let embedder = node.ingest_embedder(p.embed_threads).map_err(|e| Failure(format!("embedding model: {e}")))?;
    let counter = EmbedderCounter::new(&embedder)?;
    let (specs, embed_texts) = chunk(&text, class, rel, &counter, &levels)?;
    let file_level = specs.iter().map(|s| s.level).min().unwrap_or(lowest);
    let n = specs.len();
    let mut converter = text.converter.clone();
    if let Some(note) = &tabular_note {
        // The ledger keeps the text outcome; a tabular refusal is noted in the converter field
        // only when there is no text either (it is then the file's reason).
        if n == 0 && ext == "parquet" {
            return record(node, sid, rel, stat, Some(&hash), Outcome::Skipped(format!("tabular: {note}")));
        }
        converter.push_str("+tabular-skipped");
    } else if is_tabular(rel) && node.tabular.is_some() {
        converter.push_str("+tabular");
    }
    let update = FileUpdate {
        source_id: sid,
        rel_path: rel.to_string(),
        stat,
        content_hash: hash,
        converter,
        converter_version: text.converter_version.clone(),
        level: file_level,
        store_text: !text.is_source || p.transient,
        chunks: specs,
    };
    let mut prepared = node.index.prepare(update, &text.text)?;
    let need = node.index.chunks_needing_vectors(&prepared)?;
    let embedded = need.len();
    for batch in need.chunks(p.embed_batch.max(1)) {
        if let Err(i) = ctx.check() {
            return interrupted(i);
        }
        let texts: Vec<&str> = batch.iter().map(|&i| embed_texts[i].as_str()).collect();
        let vectors = embedder.embed_documents(&texts).map_err(|e| Failure(format!("embedding: {e}")))?;
        for (&i, v) in batch.iter().zip(vectors) {
            node.index.attach_vector(&mut prepared, i, &pad(v, node.index_dim))?;
        }
    }
    if let Err(i) = ctx.check() {
        return interrupted(i);
    }
    // The file may have changed while it was read; the next event or scan sees it again, and
    // read-time verification never serves text that no longer matches.
    node.index.writer().index_file(&prepared)?;
    node.routing.note_indexed(&prepared, rel);
    Ok(Done::Indexed { chunks: n, embedded })
}

/// The ledger row this new file was moved from: same source, same size, same content, and its
/// old path gone from disk. Costs one extra read of each new file.
fn moved_from(
    node: &Node,
    sid: SourceId,
    root: &Path,
    abs: &Path,
    stat: FileStat,
) -> Result<Option<index::FileRecord>, Failure> {
    if stat.size == 0 {
        return Ok(None);
    }
    let Ok(bytes) = std::fs::read(abs) else { return Ok(None) };
    let hash = content_hash(&bytes);
    drop(bytes);
    let candidates = node.index.reader()?.files_with_content(&hash)?;
    Ok(candidates
        .into_iter()
        .find(|f| f.source_id == sid && f.stat.size == stat.size && !root.join(&f.rel_path).exists()))
}

fn record(
    node: &Node,
    sid: SourceId,
    rel: &str,
    stat: FileStat,
    hash: Option<&index::ContentHash>,
    outcome: Outcome,
) -> Result<Done, Failure> {
    node.index.writer().record_outcome(sid, rel, stat, hash, &outcome)?;
    Ok(Done::Recorded(outcome))
}

/// Records a failure for `rel` (the job could not finish). The stat recorded is the file's
/// current one, so an unchanged file is not retried on every scan; an edit retries it.
pub fn record_failure(node: &Node, sid: SourceId, rel: &str, abs: &Path, reason: &str) -> Result<(), Failure> {
    let stat = stat_path(abs).unwrap_or(FileStat { size: 0, mtime_ns: 0 });
    node.index.writer().record_outcome(sid, rel, stat, None, &Outcome::Failed(reason.to_string()))?;
    Ok(())
}

/// Converts a file through the worker (or in-process without one).
fn convert(node: &Node, abs: &Path) -> Result<Text, Outcome> {
    let mut sink = convert::Collected::default();
    let opts = convert::Options::default();
    let outcome = match &node.worker {
        Some(cmd) => {
            convert::isolate::convert_isolated(cmd, abs, &opts, &convert::isolate::Limits::default(), &mut sink)
        }
        None => convert::convert_file(abs, &opts, &mut sink),
    };
    match outcome {
        convert::Outcome::Converted { converter, conversion, .. } => Ok(Text {
            text: sink.text,
            elements: Some(sink.elements),
            format: Format::PlainText,
            is_source: conversion.text_is_source,
            converter: serde_json::to_value(converter)
                .ok()
                .and_then(|v| v.as_str().map(str::to_string))
                .unwrap_or_else(|| "convert".into()),
            converter_version: env!("CARGO_PKG_VERSION").into(),
        }),
        convert::Outcome::Skipped { reason, .. } => Err(Outcome::Skipped(reason.as_str().to_string())),
        convert::Outcome::Failed { kind, error, .. } => {
            let short: String = error.chars().take(200).collect();
            Err(Outcome::Failed(format!("{}: {short}", kind.as_str())))
        }
    }
}

/// The ingest crate's counter as the code crate's.
struct CodeCounter<'a>(&'a dyn TokenCounter);

impl code::TokenCounter for CodeCounter<'_> {
    fn count(&self, text: &str) -> Result<usize, code::TokenError> {
        self.0.count(text).map_err(|e| code::TokenError(e.to_string()))
    }
    fn max_tokens(&self) -> Option<usize> {
        self.0.max_tokens()
    }
}

/// A chunker configuration that fits the model: the class budget (400) and context reserve
/// (32) are shrunk for a model with a smaller limit (the vendored test model has 22 tokens).
pub fn fit(mut cfg: ChunkerConfig, limit: Option<usize>) -> ChunkerConfig {
    if let Some(limit) = limit {
        if cfg.budget + cfg.context_reserve > limit {
            cfg.context_reserve = cfg.context_reserve.min(limit / 4);
            cfg.budget = limit - cfg.context_reserve;
        }
    }
    cfg
}

/// Line numbers (1-based) of byte offsets, computed in one forward pass.
struct Lines<'a> {
    text: &'a str,
    pos: usize,
    line: u64,
}

impl Lines<'_> {
    fn at(&mut self, offset: usize) -> u64 {
        let offset = offset.min(self.text.len());
        if offset < self.pos {
            self.pos = 0;
            self.line = 1;
        }
        self.line += self.text.as_bytes()[self.pos..offset].iter().filter(|&&b| b == b'\n').count() as u64;
        self.pos = offset;
        self.line
    }
}

/// Chunks a file's text into index rows and the texts to embed for them.
fn chunk(
    t: &Text,
    class: FileClass,
    rel: &str,
    counter: &EmbedderCounter<'_>,
    levels: &FileLevels,
) -> Result<(Vec<ChunkSpec>, Vec<String>), Failure> {
    let text = t.text.as_str();
    let mut lines = Lines { text, pos: 0, line: 1 };
    let mut level_of = |start: usize, end: usize| -> i64 {
        if t.is_source {
            let a = lines.at(start);
            let b = lines.at(end.saturating_sub(1).max(start));
            to_index(levels.for_lines(a, b))
        } else {
            to_index(levels.strictest())
        }
    };
    let mut specs = Vec::new();
    let mut embeds = Vec::new();
    let budgets = Budgets::default();
    let cfg = fit(budgets.config(class), counter.max_tokens());

    if class == FileClass::Code && t.elements.is_none() {
        let opts = code::Options { budget_tokens: cfg.budget + cfg.context_reserve, ..code::Options::default() };
        match code::analyze(Path::new(rel), text, &CodeCounter(counter), &opts) {
            Ok(file) => {
                for c in &file.chunks {
                    let body = &text[c.span.clone()];
                    if body.trim().is_empty() {
                        continue;
                    }
                    let level = level_of(c.span.start, c.span.end);
                    let unit_kind = match c.unit_ref {
                        Some(_) => document::UnitKind::Symbol as u8,
                        None => document::UnitKind::None as u8,
                    };
                    specs.push(ChunkSpec {
                        start: c.span.start,
                        end: c.span.end,
                        unit_kind,
                        unit_ref: c.unit_ref.clone(),
                        level,
                        band: band_of(level),
                    });
                    embeds.push(c.embed_text(text));
                }
                return Ok((specs, embeds));
            }
            Err(_) => { /* fall back to the line-based parser below */ }
        }
    }

    let chunker = Chunker::new(cfg, counter)?;
    let elements: document::Elements<'_> = match &t.elements {
        Some(els) => Box::new(Covering::new(text, els.clone().into_iter())),
        None => document::parse(text, &t.format),
    };
    for c in chunker.chunks(text, elements) {
        let c = c?;
        let level = level_of(c.start, c.end);
        let spec = c.to_spec(text, level, band_of(level));
        embeds.push(chunker.embed_text(&c, text)?.into_owned());
        specs.push(spec);
    }
    Ok((specs, embeds))
}

/// `Arc` helper for jobs.
pub type SharedNode = Arc<Node>;
