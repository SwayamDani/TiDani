//! Structure-first chunking packed to a token budget (RFC 0002 §3.5).
//!
//! # How a file becomes chunks
//!
//! The chunker reads an element stream ([`crate::document`]) and turns each
//! element into one or more *pieces*:
//!
//! - an element that fits the budget is one piece;
//! - an element that does not is split into its atoms: table rows, list
//!   items, code lines, or sentences for everything else. An atom that still
//!   does not fit is split at sentences (list items) and then at token
//!   boundaries, preferring the end of a word. Only an atom that alone
//!   exceeds the budget is ever cut inside; such chunks are flagged
//!   [`Chunk::forced_split`].
//!
//! Pieces are packed greedily. Each piece carries the quality of a break
//! just before it: before a heading (higher for higher levels) > before a
//! symbol > at a page break > between elements > between rows, items and
//! code lines > between sentences > inside a sentence. A break directly after
//! a heading has quality 0 and is taken only if nothing else fits, so a
//! heading travels with the content it introduces. When the next piece would
//! overflow, the chunk is cut at the best break that leaves it at least
//! `min_fill` full (the latest such break on ties); the pieces after the cut
//! start the next chunk. If the chunk would be less than `min_fill` full
//! without the next element, that element is split into its atoms instead,
//! so small sections are merged and chunks stay near the budget.
//!
//! A slide or sheet boundary always ends a chunk ([`Unit::is_hard_boundary`]).
//! So does a table of at least [`ChunkerConfig::own_chunk_table_rows`] rows
//! (default 3), at both ends; headings directly before it stay with it. A
//! table inside a 400-token chunk of prose has a vector that is mostly the
//! prose's, so it ranks poorly in the dense lane for a question about the
//! table.
//!
//! # Guarantees (tested)
//!
//! - A chunk is the byte range `start..end` of the text; reading those bytes
//!   gives exactly the chunk. Chunks are in order and disjoint, and every
//!   non-whitespace byte of the text is in exactly one chunk.
//! - No chunk exceeds the budget as measured by the [`TokenCounter`]. With a
//!   counter that is not additive at whitespace, every chunk is recounted.
//! - Same text, elements, counter and configuration: same chunks, same
//!   [`Chunk::text_hash`].
//! - Memory is bounded by the budget, not by the file: elements are read
//!   lazily, oversized elements are split lazily, and chunks are yielded as
//!   soon as they are final (at most a couple are buffered).
//!
//! # Heading path and the embedded context
//!
//! Each chunk records the headings it sits under that are *not* inside its
//! own span ([`Chunk::heading_path`]), and for a chunk that starts inside a
//! table, the table's header row. [`Chunker::embed_text`] prepends these
//! (as `A > B > C`, at most `context_reserve` tokens) to the chunk text for
//! embedding only. The stored text is still read from the file at the
//! chunk's span, so nothing is stored twice; the heading path is metadata,
//! and [`Chunk::to_spec`] puts it in the index's `unit_ref` (kind
//! `Section`) when the chunk has no page, slide, sheet or symbol.
//!
//! Why embed it: a chunk from the middle of "Installation > Linux" often
//! never says "Linux"; without the path its vector cannot match a question
//! about installing on Linux. The keyword index is not given the path (the
//! index tokenises exactly the stored span), so a keyword hit still means
//! the words are in the returned text.
//!
//! # Overlap
//!
//! None. Chunks break at structural boundaries, so a fact is rarely cut in
//! two at 400 tokens (README, "No overlap"), so overlap would only add
//! duplicated tokens to embed and index.

use crate::document::{text::list_items, Element, ElementKind, Unit};
use crate::error::{Error, Result};
use crate::segment::{self, lines, sentences};
use crate::tokens::TokenCounter;
use crate::FileClass;
use std::borrow::Cow;
use std::collections::{BTreeMap, VecDeque};
use std::ops::Range;
use std::sync::Arc;

/// Chunk budget the RFC sets as the default (§3.5).
pub const DEFAULT_BUDGET: usize = 400;

/// Chunk budget for code files (SWA-25).
pub const CODE_BUDGET: usize = 480;

/// Chunker settings.
#[derive(Debug, Clone, PartialEq)]
pub struct ChunkerConfig {
    /// Most tokens in a chunk.
    pub budget: usize,
    /// Least fill (fraction of the budget) a chunk is cut at when a better
    /// break exists further on; also the fill below which the next element
    /// is split rather than moved whole to the next chunk.
    pub min_fill: f32,
    /// Tokens reserved for the heading-path context added for embedding.
    /// `budget + context_reserve` must not exceed the model's limit.
    pub context_reserve: usize,
    /// A table with at least this many rows gets chunks of its own: the
    /// chunk before it ends at the table (unless it ends in a heading, which
    /// stays with the table), and the table's last chunk ends with it. So
    /// its vector is the table's, not diluted by the prose around it. 0: off.
    pub own_chunk_table_rows: usize,
}

impl Default for ChunkerConfig {
    fn default() -> Self {
        ChunkerConfig { budget: DEFAULT_BUDGET, min_fill: 0.5, context_reserve: 32, own_chunk_table_rows: 3 }
    }
}

impl ChunkerConfig {
    /// The default configuration with another budget.
    pub fn with_budget(budget: usize) -> Self {
        ChunkerConfig { budget, ..Default::default() }
    }
}

/// Budgets per file class (RFC §3.5: "configurable per file class").
#[derive(Debug, Clone, PartialEq)]
pub struct Budgets {
    /// Budget for classes without their own entry.
    pub default: usize,
    /// Per-class budgets.
    pub per_class: BTreeMap<FileClass, usize>,
}

impl Default for Budgets {
    fn default() -> Self {
        // Code chunks are packed to the budget from whole symbols, so they end well below it
        // (about 250 of 432 tokens on a mixed corpus): a larger budget (up to the model's limit
        // with the context reserve, 480 + 32 = 512) means fewer chunks, each costing a vector.
        Budgets { default: DEFAULT_BUDGET, per_class: BTreeMap::from([(FileClass::Code, CODE_BUDGET)]) }
    }
}

impl Budgets {
    /// The configuration for a class.
    pub fn config(&self, class: FileClass) -> ChunkerConfig {
        ChunkerConfig::with_budget(*self.per_class.get(&class).unwrap_or(&self.default))
    }
}

/// A heading on a chunk's path.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Heading {
    /// 1 to 6.
    pub level: u8,
    /// Byte range of the heading's text.
    pub title: Range<usize>,
}

/// One chunk: a byte range of the text and its metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chunk {
    /// Position in the file, from 0.
    pub ordinal: u32,
    /// Start byte.
    pub start: usize,
    /// End byte (exclusive).
    pub end: usize,
    /// Tokens, as the counter measures `text[start..end]`.
    pub tokens: u32,
    /// Unit of the chunk's first element.
    pub unit: Option<Unit>,
    /// Last page, when the chunk spans pages.
    pub last_page: Option<u32>,
    /// Headings above the chunk that are not inside it, outermost first.
    pub heading_path: Arc<[Heading]>,
    /// The table header row, when the chunk starts inside a table whose
    /// header is in an earlier chunk.
    pub table_header: Option<Range<usize>>,
    /// Unkeyed 64-bit BLAKE3 of the chunk's text (the index keys its own
    /// hash; this one is for callers and tests).
    pub text_hash: u64,
    /// The chunk was cut inside a table row, code line or sentence because
    /// that alone exceeded the budget.
    pub forced_split: bool,
}

impl Chunk {
    /// The chunk's text.
    pub fn text<'a>(&self, text: &'a str) -> &'a str {
        &text[self.start..self.end]
    }

    /// The heading path as text, `A > B > C`.
    pub fn heading_path_text(&self, text: &str) -> String {
        let mut s = String::new();
        for (i, h) in self.heading_path.iter().enumerate() {
            if i > 0 {
                s.push_str(" > ");
            }
            s.push_str(&text[h.title.clone()]);
        }
        s
    }

    /// The index's `unit_kind` and `unit_ref`: the unit when there is one
    /// (pages as `3` or `3-4`), else the heading path as a section.
    pub fn unit_ref(&self, text: &str) -> (u8, Option<String>) {
        use crate::document::UnitKind;
        match &self.unit {
            Some(Unit::Page(p)) => match self.last_page {
                Some(l) if l != *p => (UnitKind::Page as u8, Some(format!("{p}-{l}"))),
                _ => (UnitKind::Page as u8, Some(p.to_string())),
            },
            Some(u) => (u.kind() as u8, Some(u.label())),
            None if !self.heading_path.is_empty() => (UnitKind::Section as u8, Some(self.heading_path_text(text))),
            None => (UnitKind::None as u8, None),
        }
    }

    /// The index's chunk row for this chunk.
    pub fn to_spec(&self, text: &str, level: i64, band: u8) -> index::ChunkSpec {
        let (unit_kind, unit_ref) = self.unit_ref(text);
        index::ChunkSpec { start: self.start, end: self.end, unit_kind, unit_ref, level, band }
    }
}

/// Unkeyed 64-bit BLAKE3 of a text.
pub fn text_hash(text: &str) -> u64 {
    let h = blake3::hash(text.as_bytes());
    let mut b = [0u8; 8];
    b.copy_from_slice(&h.as_bytes()[..8]);
    u64::from_le_bytes(b)
}

/// The chunker: a configuration and a token counter.
pub struct Chunker<C> {
    cfg: ChunkerConfig,
    counter: C,
}

impl<C: TokenCounter> Chunker<C> {
    /// Checks the budget against the counter's model limit.
    pub fn new(cfg: ChunkerConfig, counter: C) -> Result<Self> {
        if cfg.budget < 8 {
            return Err(Error::Config(format!("budget {} is below 8 tokens", cfg.budget)));
        }
        if !(0.0..=1.0).contains(&cfg.min_fill) {
            return Err(Error::Config(format!("min_fill {} is not in 0..=1", cfg.min_fill)));
        }
        if let Some(max) = counter.max_tokens() {
            if cfg.budget + cfg.context_reserve > max {
                return Err(Error::Config(format!(
                    "budget {} + context reserve {} exceeds the model's {} tokens",
                    cfg.budget, cfg.context_reserve, max
                )));
            }
        }
        Ok(Chunker { cfg, counter })
    }

    /// The configuration.
    pub fn config(&self) -> &ChunkerConfig {
        &self.cfg
    }

    /// The counter.
    pub fn counter(&self) -> &C {
        &self.counter
    }

    /// Chunks `text`, reading `elements` lazily.
    pub fn chunks<'a, I>(&'a self, text: &'a str, elements: I) -> Chunks<'a, C, I>
    where
        I: Iterator<Item = Element>,
    {
        Chunks {
            ch: self,
            text,
            elements,
            buf: VecDeque::new(),
            sum: 0,
            out: VecDeque::new(),
            explode: None,
            path: Arc::from(Vec::new()),
            unit: None,
            next_quality: None,
            after_table: false,
            ordinal: 0,
            done: false,
        }
    }

    /// What to embed for a chunk: the heading path and table header (at most
    /// `context_reserve` tokens, outermost headings dropped first) on one line,
    /// then the chunk text. Just the chunk text when there is no context.
    pub fn embed_text<'a>(&self, chunk: &Chunk, text: &'a str) -> Result<Cow<'a, str>> {
        let body = chunk.text(text);
        let header = chunk.table_header.as_ref().map(|r| &text[r.clone()]);
        let titles: Vec<&str> = chunk.heading_path.iter().map(|h| text[h.title.clone()].trim()).collect();
        let mut from = 0;
        while from <= titles.len() {
            let mut ctx = titles[from..].join(" > ");
            if let Some(h) = header {
                if !ctx.is_empty() {
                    ctx.push('\n');
                }
                ctx.push_str(h);
            }
            if ctx.is_empty() {
                return Ok(Cow::Borrowed(body));
            }
            if self.counter.count(&ctx)? <= self.cfg.context_reserve {
                return Ok(Cow::Owned(format!("{ctx}\n{body}")));
            }
            from += 1;
        }
        Ok(Cow::Borrowed(body))
    }
}

/// `parts` widened so that together they cover `span`: text between two
/// parts (a Markdown table's delimiter row) joins the following part, text
/// after the last joins the last.
fn fill_parts(text: &str, span: Range<usize>, parts: Vec<Range<usize>>) -> impl Iterator<Item = Range<usize>> + '_ {
    let n = parts.len();
    let mut prev = span.start;
    parts.into_iter().enumerate().map(move |(i, p)| {
        let end = if i + 1 == n { span.end } else { p.end.max(prev) };
        let r = segment::trim(text, prev..end);
        prev = end;
        r
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum QualityRule {
    Fixed(u8),
    CodeLine,
}

const Q_INSIDE: u8 = 1;
const Q_SENTENCE: u8 = 2;
const Q_ROW: u8 = 3;
const Q_ELEMENT: u8 = 4;
const Q_PAGE: u8 = 5;
const Q_SYMBOL: u8 = 10;

fn heading_quality(level: u8) -> u8 {
    // Level 1 -> 16 ... level 6 -> 11: always above any other break.
    17 - level.clamp(1, 6)
}

struct Piece {
    start: usize,
    end: usize,
    tokens: usize,
    quality: u8,
    unit: Option<Unit>,
    path: Arc<[Heading]>,
    heading: bool,
    table_header: Option<Range<usize>>,
    /// Ends or starts inside a word: counts are not additive.
    exact: bool,
    forced: bool,
    /// The whole element, if this piece is one and may still be split.
    element: Option<Box<Element>>,
}

enum Frame<'a> {
    Ranges { it: Box<dyn Iterator<Item = Range<usize>> + 'a>, child: Child, rule: QualityRule, last_end: Option<usize> },
    Tokens { pos: usize, end: usize },
}

#[derive(Clone, Copy)]
enum Child {
    Sentences,
    Tokens,
}

struct Explode<'a> {
    stack: Vec<Frame<'a>>,
    /// Quality for the next piece (the break before the element or atom).
    first_quality: Option<u8>,
    unit: Option<Unit>,
    path: Arc<[Heading]>,
    table_header: Option<Range<usize>>,
}

/// Iterator over the chunks of one text. Yields `Err` once and stops if the
/// counter fails.
pub struct Chunks<'a, C, I> {
    ch: &'a Chunker<C>,
    text: &'a str,
    elements: I,
    buf: VecDeque<Piece>,
    sum: usize,
    out: VecDeque<Chunk>,
    explode: Option<Explode<'a>>,
    path: Arc<[Heading]>,
    unit: Option<Unit>,
    next_quality: Option<u8>,
    /// The last element was a table with chunks of its own: end the chunk
    /// before the next element.
    after_table: bool,
    ordinal: u32,
    done: bool,
}

impl<C: TokenCounter, I: Iterator<Item = Element>> Iterator for Chunks<'_, C, I> {
    type Item = Result<Chunk>;

    fn next(&mut self) -> Option<Result<Chunk>> {
        loop {
            if let Some(c) = self.out.pop_front() {
                return Some(Ok(c));
            }
            if self.done {
                return None;
            }
            if let Err(e) = self.step() {
                self.done = true;
                self.buf.clear();
                return Some(Err(e));
            }
        }
    }
}

impl<'a, C: TokenCounter, I: Iterator<Item = Element>> Chunks<'a, C, I> {
    fn budget(&self) -> usize {
        self.ch.cfg.budget
    }

    fn min_fill_tokens(&self) -> usize {
        (self.budget() as f32 * self.ch.cfg.min_fill) as usize
    }

    /// Bytes above which an element is split without counting it whole
    /// first. Only an efficiency bound: pieces are always counted.
    fn big(&self) -> usize {
        self.budget().saturating_mul(16)
    }

    fn step(&mut self) -> Result<()> {
        if let Some(mut ex) = self.explode.take() {
            if let Some(p) = self.explode_next(&mut ex)? {
                self.explode = Some(ex);
                return self.push(p);
            }
            return Ok(());
        }
        let Some(el) = self.elements.next() else {
            self.flush()?;
            self.done = true;
            return Ok(());
        };
        self.element(el)
    }

    fn take_quality(&mut self, q: u8) -> u8 {
        match self.next_quality.take() {
            Some(n) => n.max(q),
            None => q,
        }
    }

    fn element(&mut self, el: Element) -> Result<()> {
        // A table with chunks of its own (`own_chunk_table_rows`).
        if std::mem::take(&mut self.after_table) {
            self.flush()?;
        }
        let min_rows = self.ch.cfg.own_chunk_table_rows;
        if min_rows > 0
            && matches!(el.kind, ElementKind::Table { .. })
            && el.parts.as_ref().map_or(0, |p| p.len()) >= min_rows
        {
            // End the chunk before the table, keeping any headings that
            // directly precede it with it.
            let headings = self.buf.iter().rev().take_while(|p| p.heading).count();
            while self.buf.len() > headings {
                let n = self.buf.len() - headings;
                self.emit(n)?;
            }
            self.after_table = true;
        }
        // Units.
        if el.unit != self.unit {
            let hard = el.unit.as_ref().is_some_and(Unit::is_hard_boundary)
                || self.unit.as_ref().is_some_and(Unit::is_hard_boundary);
            if hard {
                self.flush()?;
            } else if matches!(el.unit, Some(Unit::Symbol(_))) {
                self.next_quality = Some(self.next_quality.unwrap_or(0).max(Q_SYMBOL));
            }
            self.unit = el.unit.clone();
        }
        match el.kind {
            ElementKind::PageBreak => {
                self.next_quality = Some(self.next_quality.unwrap_or(0).max(Q_PAGE));
                return Ok(());
            }
            ElementKind::Slide | ElementKind::Sheet => {
                self.flush()?;
                return Ok(());
            }
            _ => {}
        }
        let span = segment::trim(self.text, el.span.clone());
        if span.is_empty() {
            return Ok(());
        }
        if let ElementKind::Heading { level, title } = &el.kind {
            let level = *level;
            let mut path: Vec<Heading> = self.path.iter().filter(|h| h.level < level).cloned().collect();
            let ancestors: Arc<[Heading]> = Arc::from(path.clone());
            path.push(Heading { level, title: title.clone() });
            self.path = Arc::from(path);
            let q = self.take_quality(heading_quality(level));
            if span.len() <= self.big() {
                let tokens = self.ch.counter.count(&self.text[span.clone()])?;
                if tokens <= self.budget() {
                    return self.push(Piece {
                        start: span.start,
                        end: span.end,
                        tokens,
                        quality: q,
                        unit: self.unit.clone(),
                        path: ancestors,
                        heading: true,
                        table_header: None,
                        exact: false,
                        forced: false,
                        element: None,
                    });
                }
            }
            // An absurdly long heading: split it like a paragraph.
            let ex = self.start_explode(Element::new(ElementKind::Paragraph, span), q, ancestors);
            self.explode = Some(ex);
            return Ok(());
        }
        let q = self.take_quality(Q_ELEMENT);
        if span.len() <= self.big() {
            let tokens = self.ch.counter.count(&self.text[span.clone()])?;
            if tokens <= self.budget() {
                let unit = self.unit.clone();
                let path = self.path.clone();
                return self.push(Piece {
                    start: span.start,
                    end: span.end,
                    tokens,
                    quality: q,
                    unit,
                    path,
                    heading: false,
                    table_header: None,
                    exact: false,
                    forced: false,
                    element: Some(Box::new(Element { span, ..el })),
                });
            }
        }
        let path = self.path.clone();
        let ex = self.start_explode(Element { span, ..el }, q, path);
        self.explode = Some(ex);
        Ok(())
    }

    fn start_explode(&self, el: Element, first_quality: u8, path: Arc<[Heading]>) -> Explode<'a> {
        let text = self.text;
        let span = el.span.clone();
        let mut table_header = None;
        let frame = match (&el.kind, el.parts) {
            (ElementKind::Table { header }, parts) => {
                table_header = header.clone();
                let it: Box<dyn Iterator<Item = Range<usize>> + 'a> = match parts {
                    Some(p) => Box::new(fill_parts(text, span, p)),
                    None => Box::new(lines(text, span)),
                };
                Frame::Ranges { it, child: Child::Tokens, rule: QualityRule::Fixed(Q_ROW), last_end: None }
            }
            (ElementKind::List, parts) => {
                let it: Box<dyn Iterator<Item = Range<usize>> + 'a> = match parts {
                    Some(p) => Box::new(fill_parts(text, span, p)),
                    None => Box::new(list_items(text, span)),
                };
                Frame::Ranges { it, child: Child::Sentences, rule: QualityRule::Fixed(Q_ROW), last_end: None }
            }
            (ElementKind::CodeBlock { .. }, _) => Frame::Ranges {
                it: Box::new(lines(text, span)),
                child: Child::Tokens,
                rule: QualityRule::CodeLine,
                last_end: None,
            },
            (_, parts) => {
                let it: Box<dyn Iterator<Item = Range<usize>> + 'a> = match parts {
                    Some(p) => Box::new(fill_parts(text, span, p)),
                    None => Box::new(sentences(text, span)),
                };
                Frame::Ranges { it, child: Child::Tokens, rule: QualityRule::Fixed(Q_SENTENCE), last_end: None }
            }
        };
        Explode { stack: vec![frame], first_quality: Some(first_quality), unit: self.unit.clone(), path, table_header }
    }

    fn explode_next(&self, ex: &mut Explode<'a>) -> Result<Option<Piece>> {
        let text = self.text;
        let budget = self.budget();
        loop {
            let Some(top) = ex.stack.last_mut() else {
                return Ok(None);
            };
            match top {
                Frame::Ranges { it, child, rule, last_end } => {
                    let Some(r) = it.next() else {
                        ex.stack.pop();
                        continue;
                    };
                    let r = if matches!(rule, QualityRule::CodeLine) {
                        // Keep indentation; drop trailing whitespace only.
                        r.start..r.start + text[r.clone()].trim_end().len()
                    } else {
                        segment::trim(text, r)
                    };
                    if r.is_empty() {
                        continue;
                    }
                    let q = match rule {
                        QualityRule::Fixed(q) => *q,
                        QualityRule::CodeLine => {
                            let indent0 = !text[r.clone()].starts_with([' ', '\t']);
                            let blank_before =
                                last_end.map(|e| text[e..r.start].matches('\n').count() >= 2).unwrap_or(false);
                            Q_SENTENCE + u8::from(indent0) + u8::from(blank_before) * 2
                        }
                    };
                    *last_end = Some(r.end);
                    let child = *child;
                    let q = ex.first_quality.take().unwrap_or(q);
                    // Header row of a table: no header context for itself.
                    let is_header = ex.table_header.as_ref() == Some(&r);
                    if r.len() <= self.big() {
                        let tokens = self.ch.counter.count(&text[r.clone()])?;
                        if tokens <= budget {
                            return Ok(Some(Piece {
                                start: r.start,
                                end: r.end,
                                tokens,
                                quality: q,
                                unit: ex.unit.clone(),
                                path: ex.path.clone(),
                                heading: false,
                                table_header: if is_header { None } else { ex.table_header.clone() },
                                exact: false,
                                forced: false,
                                element: None,
                            }));
                        }
                    }
                    ex.first_quality = Some(q);
                    let frame = match child {
                        Child::Sentences => Frame::Ranges {
                            it: Box::new(sentences(text, r)),
                            child: Child::Tokens,
                            rule: QualityRule::Fixed(Q_SENTENCE),
                            last_end: None,
                        },
                        Child::Tokens => Frame::Tokens { pos: r.start, end: r.end },
                    };
                    ex.stack.push(frame);
                }
                Frame::Tokens { pos, end } => {
                    if *pos >= *end {
                        ex.stack.pop();
                        continue;
                    }
                    let (piece, next) = self.token_window(*pos, *end)?;
                    *pos = next;
                    let q = ex.first_quality.take().unwrap_or(Q_INSIDE);
                    let Some((r, tokens, exact)) = piece else {
                        continue;
                    };
                    return Ok(Some(Piece {
                        start: r.start,
                        end: r.end,
                        tokens,
                        quality: q,
                        unit: ex.unit.clone(),
                        path: ex.path.clone(),
                        heading: false,
                        table_header: ex.table_header.clone(),
                        exact,
                        forced: true,
                        element: None,
                    }));
                }
            }
        }
    }

    /// The next window of at most `budget` tokens starting at `pos`, cut at a
    /// token end (preferably a word end). Returns the piece (range, exact
    /// tokens, cut inside a word) and where the next window starts.
    #[allow(clippy::type_complexity)]
    fn token_window(&self, pos: usize, end: usize) -> Result<(Option<(Range<usize>, usize, bool)>, usize)> {
        let text = self.text;
        let budget = self.budget();
        let mut wend = (pos + budget.saturating_mul(12)).min(end);
        while !text.is_char_boundary(wend) {
            wend += 1;
        }
        let at_end = wend >= end;
        let window = &text[pos..wend];
        let spans = self.ch.counter.token_spans(window)?;
        if spans.is_empty() {
            return Ok((None, wend));
        }
        // Tokens usable: all if the window reaches the end, else all but the
        // last (the window edge may have cut it).
        let usable = if at_end { spans.len() } else { spans.len() - 1 };
        if usable == 0 {
            // One token wider than the window: take the whole window.
            let tokens = self.ch.counter.count(window)?;
            return Ok((Some((pos..wend, tokens, true)), wend));
        }
        let mut k = usable.min(budget);
        // A cut after token k-1 is at a word end when whitespace follows it.
        let word_end = |k: usize| -> bool {
            if k >= spans.len() {
                return true;
            }
            spans[k].start > spans[k - 1].end
                && window[spans[k - 1].end..spans[k].start].chars().all(char::is_whitespace)
        };
        // Prefer a word end within the last quarter of the window.
        if k < spans.len() {
            let floor = (k * 3 / 4).max(1);
            if let Some(w) = (floor..=k).rev().find(|&j| word_end(j)) {
                k = w;
            }
        }
        loop {
            // Never cut through bytes two tokens share.
            while k > 1 && k < spans.len() && spans[k].start < spans[k - 1].end {
                k -= 1;
            }
            let cut = spans[k - 1].end;
            let piece = pos..pos + cut;
            let tokens = self.ch.counter.count(&text[piece.clone()])?;
            if tokens <= budget || k == 1 {
                let exact = !word_end(k);
                let next = if k < spans.len() { pos + spans[k].start.max(cut) } else { wend };
                // Skip whitespace before the next window.
                let next = next + (text[next..end].len() - text[next..end].trim_start().len());
                return Ok((Some((segment::trim(text, piece), tokens, exact)), next));
            }
            k -= (tokens - budget).max(1).min(k - 1);
        }
    }

    fn push(&mut self, mut p: Piece) -> Result<()> {
        if let Some(last) = self.buf.back() {
            if last.heading {
                p.quality = 0;
            }
        }
        if p.element.is_some()
            && self.sum + p.tokens > self.budget()
            && self.sum < self.min_fill_tokens()
            && !self.buf.is_empty()
        {
            // Fill this chunk from the element's atoms instead of moving it
            // whole to the next one.
            if let Some(el) = p.element.take() {
                let ex = self.start_explode(*el, p.quality, p.path.clone());
                self.explode = Some(ex);
                return Ok(());
            }
        }
        p.element = None;
        self.sum += p.tokens;
        self.buf.push_back(p);
        while self.sum > self.budget() {
            let cut = self.choose_cut();
            self.emit(cut)?;
        }
        Ok(())
    }

    /// Index `i` (1..len) to cut before.
    fn choose_cut(&self) -> usize {
        let budget = self.budget();
        let min = self.min_fill_tokens();
        let mut prefix = 0usize;
        let mut best: Option<(u8, usize)> = None; // (quality, i) with fill >= min
        let mut any: Option<(u8, usize)> = None;
        let mut last_fit = 1usize;
        for (i, p) in self.buf.iter().enumerate() {
            if i > 0 && prefix <= budget {
                last_fit = i;
                if p.quality > 0 {
                    let cand = (p.quality, i);
                    if prefix >= min && best.is_none_or(|b| cand >= b) {
                        best = Some(cand);
                    }
                    if any.is_none_or(|b| cand >= b) {
                        any = Some(cand);
                    }
                }
            }
            prefix += p.tokens;
        }
        best.or(any).map(|b| b.1).unwrap_or(last_fit)
    }

    fn flush(&mut self) -> Result<()> {
        while !self.buf.is_empty() {
            if self.sum > self.budget() {
                let cut = self.choose_cut();
                self.emit(cut)?;
            } else {
                let n = self.buf.len();
                self.emit(n)?;
            }
        }
        Ok(())
    }

    /// Emits `buf[..n]` as a chunk (fewer if the exact count is over).
    fn emit(&mut self, mut n: usize) -> Result<()> {
        let text = self.text;
        let budget = self.budget();
        let verify = !self.ch.counter.additive_at_whitespace();
        let mut tokens: usize = self.buf.iter().take(n).map(|p| p.tokens).sum();
        if verify || self.buf.iter().take(n).any(|p| p.exact) {
            loop {
                let exact = self.ch.counter.count(&text[self.buf[0].start..self.buf[n - 1].end])?;
                if exact <= budget || n == 1 {
                    tokens = exact;
                    break;
                }
                n -= 1;
            }
        }
        let pieces: Vec<Piece> = self.buf.drain(..n).collect();
        self.sum = self.buf.iter().map(|p| p.tokens).sum();
        let first = &pieces[0];
        let last = &pieces[n - 1];
        let start = first.start;
        let end = last.end;
        // Common prefix of the pieces' heading paths.
        let mut depth = first.path.len();
        for p in &pieces[1..] {
            let common = first.path.iter().zip(p.path.iter()).take_while(|(a, b)| a == b).count();
            depth = depth.min(common);
        }
        let heading_path = if depth == first.path.len() { first.path.clone() } else { Arc::from(&first.path[..depth]) };
        let last_page = match (&first.unit, &last.unit) {
            (Some(Unit::Page(a)), Some(Unit::Page(b))) if a != b => Some(*b),
            _ => None,
        };
        self.out.push_back(Chunk {
            ordinal: self.ordinal,
            start,
            end,
            tokens: tokens as u32,
            unit: first.unit.clone(),
            last_page,
            heading_path,
            table_header: first.table_header.clone(),
            text_hash: text_hash(&text[start..end]),
            forced_split: pieces.iter().any(|p| p.forced),
        });
        self.ordinal += 1;
        Ok(())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::document::{self, Format};
    use crate::tokens::HeuristicCounter;

    fn chunk_all(text: &str, format: &Format, budget: usize) -> Vec<Chunk> {
        let counter = HeuristicCounter::default();
        let ch = Chunker::new(ChunkerConfig::with_budget(budget), &counter).unwrap();
        ch.chunks(text, document::parse(text, format)).collect::<Result<Vec<_>>>().unwrap()
    }

    #[test]
    fn small_document_is_one_chunk() {
        let t = "# A\n\nHello there. General Kenobi.\n";
        let c = chunk_all(t, &Format::Markdown, 400);
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].text(t), "# A\n\nHello there. General Kenobi.");
        assert!(c[0].heading_path.is_empty());
    }

    #[test]
    fn rejects_budget_above_model() {
        let counter = HeuristicCounter::default();
        assert!(Chunker::new(ChunkerConfig::with_budget(500), &counter).is_err());
        assert!(Chunker::new(ChunkerConfig::with_budget(478), &counter).is_ok());
    }
}
