//! The document model of RFC 0002 §5.1: a document is a stream of
//! [`Element`]s, each with its byte span in the text the chunk offsets will
//! point into (the file's own bytes for plain UTF-8 files, the converted text
//! otherwise) and, where the format has one, a structural [`Unit`].
//!
//! Parsers here: plain text ([`text`]), Markdown ([`markdown`]) and a
//! line-based fallback for code ([`code`]). Later converters (PDF, Office,
//! EPUB, HTML) emit the same elements over their converted text; the chunker
//! does not know which parser produced a stream.
//!
//! What a stream must satisfy (checked by [`Covering`], which every parser
//! here is wrapped in):
//! - spans are in order, disjoint, on character boundaries;
//! - every non-whitespace byte of the text is inside some element's span
//!   (marker elements such as [`ElementKind::PageBreak`] may be empty);
//! - `parts`, when given, lie inside the element's span, in order.
//!
//! Elements are produced lazily: parsing a large file holds one element at a
//! time, never the whole list.
//!
//! This is the node's one element model: the `convert` crate re-exports it
//! (its converters emit these types and its isolated worker serialises them),
//! which is why every type derives `serde`. Two things exist mainly for
//! converters: [`ElementKind::Comment`] (reviewer comments in docx, odt, rtf,
//! doc, pptx) and [`Element::label`] (header/footer role, comment author,
//! sheet name on a sheet's tables, `chart`, `headers`, `output`). The chunker
//! treats a comment like a paragraph and ignores labels.

pub mod code;
pub mod markdown;
pub mod text;

use std::ops::Range;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

/// Kind of a structural unit, as stored in the index's `chunks.unit_kind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum UnitKind {
    /// No unit.
    None = 0,
    /// A page (PDF, plain text with form feeds).
    Page = 1,
    /// A slide (pptx, odp).
    Slide = 2,
    /// A sheet (spreadsheets).
    Sheet = 3,
    /// A code symbol (function, class, ...).
    Symbol = 4,
    /// A section: `unit_ref` is the heading path.
    Section = 5,
}

/// A structural unit an element belongs to; reported with results (§7).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Unit {
    /// 1-based page number.
    Page(u32),
    /// 1-based slide number.
    Slide(u32),
    /// Sheet name.
    Sheet(Arc<str>),
    /// Symbol name (qualified, as the code crate reports it).
    Symbol(Arc<str>),
}

impl Unit {
    /// The index's `unit_kind` for this unit.
    pub fn kind(&self) -> UnitKind {
        match self {
            Unit::Page(_) => UnitKind::Page,
            Unit::Slide(_) => UnitKind::Slide,
            Unit::Sheet(_) => UnitKind::Sheet,
            Unit::Symbol(_) => UnitKind::Symbol,
        }
    }

    /// Whether a chunk may never span two different units of this kind.
    /// Slides and sheets are separate things a user names; pages are an
    /// accident of layout and symbols are packed when small.
    pub fn is_hard_boundary(&self) -> bool {
        matches!(self, Unit::Slide(_) | Unit::Sheet(_))
    }

    /// The index's `unit_ref` text.
    pub fn label(&self) -> String {
        match self {
            Unit::Page(n) | Unit::Slide(n) => n.to_string(),
            Unit::Sheet(s) | Unit::Symbol(s) => s.to_string(),
        }
    }
}

/// What an element is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ElementKind {
    /// A heading. `title` is the byte range of its text without markup.
    Heading {
        /// 1 (top) to 6.
        level: u8,
        /// The heading's text, without `#` or underline.
        title: Range<usize>,
    },
    /// A paragraph of prose (also block quotes, HTML blocks, front matter).
    Paragraph,
    /// A list; `parts` are its top-level items when known.
    List,
    /// A table; `parts` are its rows when known (else one row per line).
    /// `header` is the header row, if the format marks one.
    Table {
        /// The header row's span.
        header: Option<Range<usize>>,
    },
    /// A code block (a fenced block in Markdown, a whole code file's block).
    CodeBlock {
        /// Language from the fence's info string or the file's extension.
        language: Option<Arc<str>>,
    },
    /// Start of a slide; following elements carry `Unit::Slide`.
    Slide,
    /// A slide's speaker notes.
    SpeakerNotes,
    /// A running header (kept once, not per page, by the converter).
    Header,
    /// A running footer.
    Footer,
    /// A footnote or endnote.
    Footnote,
    /// A page break; following elements carry the next `Unit::Page`.
    PageBreak,
    /// Start of a sheet; following elements carry `Unit::Sheet`.
    Sheet,
    /// A reviewer comment or annotation (docx, odt, rtf, doc, pptx); the
    /// author, when known, is in [`Element::label`].
    Comment,
}

impl ElementKind {
    /// Marker elements carry no text of their own that needs indexing.
    pub fn is_marker(&self) -> bool {
        matches!(self, ElementKind::PageBreak | ElementKind::Slide | ElementKind::Sheet)
    }

    /// A short lower-case name, for logs, tests and the CLI.
    pub fn name(&self) -> &'static str {
        match self {
            ElementKind::Heading { .. } => "heading",
            ElementKind::Paragraph => "paragraph",
            ElementKind::List => "list",
            ElementKind::Table { .. } => "table",
            ElementKind::CodeBlock { .. } => "code_block",
            ElementKind::Slide => "slide",
            ElementKind::SpeakerNotes => "speaker_notes",
            ElementKind::Header => "header",
            ElementKind::Footer => "footer",
            ElementKind::Footnote => "footnote",
            ElementKind::PageBreak => "page_break",
            ElementKind::Sheet => "sheet",
            ElementKind::Comment => "comment",
        }
    }
}

/// One element of a document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Element {
    /// What it is.
    pub kind: ElementKind,
    /// Byte range in the text.
    pub span: Range<usize>,
    /// The unit it belongs to.
    pub unit: Option<Unit>,
    /// Sub-ranges the chunker must not cut inside (table rows, list items),
    /// when the parser knows them. `None` means "derive": one row per line
    /// for tables and code, items by list markers for lists, sentences for
    /// the rest.
    pub parts: Option<Vec<Range<usize>>>,
    /// A short structural label where the source has one (see the module
    /// documentation). The chunker ignores it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<Arc<str>>,
}

impl Element {
    /// An element with no unit, parts or label.
    pub fn new(kind: ElementKind, span: Range<usize>) -> Element {
        Element { kind, span, unit: None, parts: None, label: None }
    }
}

/// How to parse a text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Format {
    /// Plain text: paragraphs at blank lines, form feeds as page breaks,
    /// simple tables, lists and headings recognised.
    PlainText,
    /// CommonMark with GFM tables, footnotes and front matter.
    Markdown,
    /// Source code without a symbol parser: blocks at blank lines.
    Code {
        /// Language, for the code blocks' metadata.
        language: Option<String>,
    },
}

impl Format {
    /// The format for a path, by class.
    pub fn for_path(path: &std::path::Path) -> Format {
        match crate::FileClass::from_path(path) {
            crate::FileClass::Markdown => Format::Markdown,
            crate::FileClass::Code => Format::Code { language: crate::FileClass::code_language(path) },
            _ => Format::PlainText,
        }
    }
}

/// A boxed element stream.
pub type Elements<'a> = Box<dyn Iterator<Item = Element> + 'a>;

/// Parses `text` lazily into elements, wrapped in [`Covering`].
pub fn parse<'a>(text: &'a str, format: &Format) -> Elements<'a> {
    match format {
        Format::PlainText => Box::new(Covering::new(text, text::parse(text))),
        Format::Markdown => Box::new(Covering::new(text, markdown::parse(text))),
        Format::Code { language } => {
            Box::new(Covering::new(text, code::parse(text, language.as_deref().map(Arc::from))))
        }
    }
}

/// Enforces the stream contract on any element iterator: drops spans that
/// are empty, out of order or not on character boundaries (after clamping
/// them to the text), clips overlaps, and inserts a [`ElementKind::Paragraph`]
/// for any gap between elements that holds non-whitespace text. A parser
/// that misses something (Markdown link reference definitions, for example,
/// produce no event) therefore never loses text from the index.
pub struct Covering<'a, I> {
    text: &'a str,
    inner: I,
    pos: usize,
    pending: Option<Element>,
    done: bool,
}

impl<'a, I: Iterator<Item = Element>> Covering<'a, I> {
    /// Wraps `inner`.
    pub fn new(text: &'a str, inner: I) -> Self {
        Covering { text, inner, pos: 0, pending: None, done: false }
    }

    fn gap(&self, from: usize, to: usize) -> Option<Element> {
        if to <= from {
            return None;
        }
        let r = crate::segment::trim(self.text, from..to);
        if r.is_empty() {
            return None;
        }
        Some(Element::new(ElementKind::Paragraph, r))
    }

    fn fix(&self, mut e: Element) -> Option<Element> {
        let len = self.text.len();
        let mut start = e.span.start.min(len).max(self.pos);
        let mut end = e.span.end.min(len);
        while !self.text.is_char_boundary(start) {
            start += 1;
        }
        while !self.text.is_char_boundary(end) {
            end -= 1;
        }
        if end < start || (end == start && !e.kind.is_marker()) {
            return None;
        }
        e.span = start..end;
        if let ElementKind::Heading { title, .. } = &mut e.kind {
            if title.start < start || title.end > end || title.start > title.end {
                *title = start..end;
            }
        }
        if let ElementKind::Table { header: Some(h) } = &mut e.kind {
            if h.start < start || h.end > end || h.start > h.end {
                e.kind = ElementKind::Table { header: None };
            }
        }
        if let Some(parts) = &mut e.parts {
            let mut last = start;
            parts.retain_mut(|p| {
                p.start = p.start.max(last);
                p.end = p.end.min(end);
                let ok = p.start < p.end && self.text.is_char_boundary(p.start) && self.text.is_char_boundary(p.end);
                if ok {
                    last = p.end;
                }
                ok
            });
            if parts.is_empty() {
                e.parts = None;
            }
        }
        Some(e)
    }
}

impl<I: Iterator<Item = Element>> Iterator for Covering<'_, I> {
    type Item = Element;

    fn next(&mut self) -> Option<Element> {
        loop {
            if let Some(e) = self.pending.take() {
                self.pos = e.span.end;
                return Some(e);
            }
            if self.done {
                return None;
            }
            match self.inner.next() {
                Some(e) => {
                    let Some(e) = self.fix(e) else { continue };
                    if let Some(g) = self.gap(self.pos, e.span.start) {
                        self.pending = Some(e);
                        self.pos = g.span.end;
                        return Some(g);
                    }
                    self.pos = e.span.end;
                    return Some(e);
                }
                None => {
                    self.done = true;
                    let g = self.gap(self.pos, self.text.len());
                    self.pos = self.text.len();
                    if g.is_some() {
                        return g;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn covering_fills_gaps_and_drops_bad_spans() {
        let text = "abc def\n\nghi\n\njkl";
        let inner = vec![
            Element::new(ElementKind::Paragraph, 4..7),
            Element::new(ElementKind::Paragraph, 2..3), // out of order: dropped
            Element::new(ElementKind::Paragraph, 14..100), // clamped
        ];
        let out: Vec<_> = Covering::new(text, inner.into_iter()).collect();
        let spans: Vec<_> = out.iter().map(|e| &text[e.span.clone()]).collect();
        assert_eq!(spans, vec!["abc", "def", "ghi", "jkl"]);
    }
}
