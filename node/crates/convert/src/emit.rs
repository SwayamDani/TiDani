//! Where converters write: a [`Sink`] receives the converted text in pieces
//! and the elements whose spans point into it, in order. [`Out`] is the
//! converters' writer: it lays blocks out in the text, keeps the running
//! offset, stamps the current unit on every element and enforces the text
//! cap. Nothing here holds the whole text unless the sink chooses to.

use std::ops::Range;
use std::sync::Arc;

use crate::document::{Element, ElementKind, Unit};
use crate::outcome::SkipReason;

/// Why a sink refused more output.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SinkError {
    /// The converted text went over the cap.
    #[error("converted text exceeds {0} bytes")]
    TooLarge(u64),
    /// The receiving end is gone (pipe closed, consumer stopped).
    #[error("output closed: {0}")]
    Closed(String),
}

/// Receives a conversion's output.
pub trait Sink {
    /// The next piece of converted text. Pieces concatenate.
    fn text(&mut self, piece: &str) -> Result<(), SinkError>;
    /// An element; its span lies within the text received so far.
    fn element(&mut self, element: Element) -> Result<(), SinkError>;
}

/// A sink that keeps everything in memory: for tests, the CLI and small
/// files converted in-process.
#[derive(Debug, Default, Clone)]
pub struct Collected {
    /// The converted text.
    pub text: String,
    /// The elements.
    pub elements: Vec<Element>,
}

impl Collected {
    /// The text of an element's span.
    pub fn span_text(&self, e: &Element) -> &str {
        self.text.get(e.span.clone()).unwrap_or("")
    }

    /// Elements of one kind (by [`ElementKind::name`]).
    pub fn of_kind<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Element> + 'a {
        self.elements.iter().filter(move |e| e.kind.name() == name)
    }

    /// The texts of the elements of one kind.
    pub fn texts_of(&self, name: &str) -> Vec<&str> {
        self.of_kind(name).map(|e| self.span_text(e)).collect()
    }
}

impl Sink for Collected {
    fn text(&mut self, piece: &str) -> Result<(), SinkError> {
        self.text.push_str(piece);
        Ok(())
    }
    fn element(&mut self, element: Element) -> Result<(), SinkError> {
        self.elements.push(element);
        Ok(())
    }
}

/// Why a converter stopped without converting.
#[derive(Debug, thiserror::Error)]
pub enum ConvertError {
    /// The sink refused output.
    #[error(transparent)]
    Sink(#[from] SinkError),
    /// Skip with a reason (encrypted, no text layer, unsupported variant,
    /// too large).
    #[error("{1}")]
    Skip(SkipReason, String),
    /// The file is malformed.
    #[error("{0}")]
    Malformed(String),
    /// Reading failed.
    #[error("{0}")]
    Io(#[from] std::io::Error),
}

impl ConvertError {
    /// A malformed-file error.
    pub fn malformed(msg: impl Into<String>) -> Self {
        ConvertError::Malformed(msg.into())
    }
    /// An encrypted-file skip.
    pub fn encrypted(msg: impl Into<String>) -> Self {
        ConvertError::Skip(SkipReason::Encrypted, msg.into())
    }
    /// An unsupported-variant skip.
    pub fn unsupported(msg: impl Into<String>) -> Self {
        ConvertError::Skip(SkipReason::Unsupported, msg.into())
    }
    /// A too-large skip.
    pub fn too_large(msg: impl Into<String>) -> Self {
        ConvertError::Skip(SkipReason::TooLarge, msg.into())
    }
}

/// Result type of converters.
pub type CResult<T> = Result<T, ConvertError>;

/// Cleans text taken from a document: CR/LF to LF, other control
/// characters (and NUL) dropped, tabs kept, non-breaking and other Unicode
/// spaces kept as they are.
pub fn clean(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' => {
                if chars.peek() != Some(&'\n') {
                    out.push('\n');
                }
            }
            '\n' | '\t' => out.push(c),
            '\u{000B}' | '\u{000C}' | '\u{2028}' | '\u{2029}' => out.push('\n'),
            c if c.is_control() => {}
            '\u{FEFF}' => {}
            c => out.push(c),
        }
    }
    out
}

/// Collapses runs of whitespace (including newlines) to one space and trims:
/// for table cells and other one-line texts.
pub fn one_line(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for w in s.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(w);
    }
    out
}

/// Trims blank lines and trailing spaces at both ends, keeping inner layout.
fn trim_block(s: &str) -> &str {
    s.trim_matches(|c: char| c.is_whitespace())
}

/// The converters' writer.
pub struct Out<'s> {
    sink: &'s mut dyn Sink,
    pos: usize,
    unit: Option<Unit>,
    elements: u64,
    max_text: u64,
    /// The previous write ended a block; the next block needs a separator.
    open: bool,
}

impl<'s> Out<'s> {
    /// A writer over `sink` that refuses more than `max_text` bytes.
    pub fn new(sink: &'s mut dyn Sink, max_text: u64) -> Self {
        Out { sink, pos: 0, unit: None, elements: 0, max_text, open: false }
    }

    /// Bytes of text written so far.
    pub fn pos(&self) -> usize {
        self.pos
    }

    /// Elements written so far.
    pub fn elements(&self) -> u64 {
        self.elements
    }

    /// Sets the unit stamped on following elements.
    pub fn set_unit(&mut self, unit: Option<Unit>) {
        self.unit = unit;
    }

    /// Writes text verbatim (no separator, no element). For converters whose
    /// converted text is the source itself.
    pub fn raw(&mut self, s: &str) -> CResult<()> {
        if s.is_empty() {
            return Ok(());
        }
        let new = self.pos as u64 + s.len() as u64;
        if new > self.max_text {
            return Err(SinkError::TooLarge(self.max_text).into());
        }
        // Large pieces go out in bounded frames, split on char boundaries.
        const PIECE: usize = 1 << 20;
        let mut rest = s;
        while !rest.is_empty() {
            let mut cut = rest.len().min(PIECE);
            while !rest.is_char_boundary(cut) {
                cut -= 1;
            }
            self.sink.text(&rest[..cut])?;
            rest = &rest[cut..];
        }
        self.pos += s.len();
        self.open = true;
        Ok(())
    }

    /// Emits an element over an absolute span already written.
    pub fn element(&mut self, mut e: Element) -> CResult<()> {
        debug_assert!(e.span.end <= self.pos);
        if e.unit.is_none() {
            e.unit = self.unit.clone();
        }
        self.elements += 1;
        self.sink.element(e)?;
        Ok(())
    }

    fn separate(&mut self) -> CResult<()> {
        if self.open {
            self.raw("\n\n")?;
        }
        Ok(())
    }

    /// Writes the block separator if one is due and returns the position
    /// where the next block starts: for converters that write a block's
    /// text with [`Out::raw`] and its elements with [`Out::element`].
    pub fn begin(&mut self) -> CResult<usize> {
        self.separate()?;
        Ok(self.pos)
    }

    /// A marker element (page break, slide, sheet) at the current position.
    pub fn marker(&mut self, kind: ElementKind, unit: Option<Unit>, label: Option<&str>) -> CResult<()> {
        self.unit = unit.clone();
        let mut e = Element::new(kind, self.pos..self.pos);
        e.unit = unit;
        e.label = label.map(Arc::from);
        self.element(e)
    }

    /// Writes one block of text as an element of `kind`. Blank text writes
    /// nothing. Returns the span written.
    pub fn block(&mut self, kind: ElementKind, text: &str) -> CResult<Option<Range<usize>>> {
        self.block_labelled(kind, text, None)
    }

    /// [`Out::block`] with a label.
    pub fn block_labelled(
        &mut self,
        kind: ElementKind,
        text: &str,
        label: Option<&str>,
    ) -> CResult<Option<Range<usize>>> {
        let cleaned = clean(text);
        let t = trim_block(&cleaned);
        if t.is_empty() {
            return Ok(None);
        }
        self.separate()?;
        let start = self.pos;
        self.raw(t)?;
        let span = start..self.pos;
        let mut e = Element::new(kind, span.clone());
        e.label = label.map(Arc::from);
        self.element(e)?;
        Ok(Some(span))
    }

    /// A paragraph.
    pub fn paragraph(&mut self, text: &str) -> CResult<()> {
        self.block(ElementKind::Paragraph, text).map(|_| ())
    }

    /// A heading of `level` (clamped to 1..=6); the title is the whole span.
    pub fn heading(&mut self, level: u8, text: &str) -> CResult<()> {
        let t = one_line(&clean(text));
        if t.is_empty() {
            return Ok(());
        }
        self.separate()?;
        let start = self.pos;
        self.raw(&t)?;
        let span = start..self.pos;
        self.element(Element::new(ElementKind::Heading { level: level.clamp(1, 6), title: span.clone() }, span))
    }

    /// A list; each item becomes one part.
    pub fn list(&mut self, items: &[String]) -> CResult<()> {
        let items: Vec<String> =
            items.iter().map(|i| trim_block(&clean(i)).to_string()).filter(|i| !i.is_empty()).collect();
        if items.is_empty() {
            return Ok(());
        }
        self.separate()?;
        let start = self.pos;
        let mut parts = Vec::with_capacity(items.len());
        for (n, item) in items.iter().enumerate() {
            if n > 0 {
                self.raw("\n")?;
            }
            let s = self.pos;
            self.raw(item)?;
            parts.push(s..self.pos);
        }
        let mut e = Element::new(ElementKind::List, start..self.pos);
        e.parts = Some(parts);
        self.element(e)
    }

    /// A table: one line per row, cells joined with `" | "`, one part per
    /// row; `header` marks the first row as the header. Empty rows are
    /// dropped.
    pub fn table(&mut self, rows: &[Vec<String>], header: bool, label: Option<&str>) -> CResult<()> {
        let lines: Vec<(usize, String)> = rows
            .iter()
            .enumerate()
            .map(|(i, r)| {
                let cells: Vec<String> = r.iter().map(|c| one_line(&clean(c))).collect();
                (i, cells.join(" | "))
            })
            .filter(|(_, l)| l.chars().any(|c| c.is_alphanumeric() || c.is_ascii_punctuation() && c != '|'))
            .collect();
        if lines.is_empty() {
            return Ok(());
        }
        self.separate()?;
        let start = self.pos;
        let mut parts = Vec::with_capacity(lines.len());
        let mut head = None;
        for (n, (i, line)) in lines.iter().enumerate() {
            if n > 0 {
                self.raw("\n")?;
            }
            let s = self.pos;
            self.raw(line)?;
            parts.push(s..self.pos);
            if header && *i == 0 {
                head = Some(s..self.pos);
            }
        }
        let mut e = Element::new(ElementKind::Table { header: head }, start..self.pos);
        e.parts = Some(parts);
        e.label = label.map(Arc::from);
        self.element(e)
    }

    /// A code block.
    pub fn code(&mut self, language: Option<&str>, text: &str) -> CResult<()> {
        let cleaned = clean(text);
        let t = cleaned.trim_end();
        let t = t.trim_start_matches('\n');
        if t.trim().is_empty() {
            return Ok(());
        }
        self.separate()?;
        let start = self.pos;
        self.raw(t)?;
        self.element(Element::new(ElementKind::CodeBlock { language: language.map(Arc::from) }, start..self.pos))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_are_separated_and_spans_exact() -> Result<(), ConvertError> {
        let mut c = Collected::default();
        let mut out = Out::new(&mut c, 1 << 20);
        out.heading(1, "  Title \n")?;
        out.paragraph("Body\r\ntext\u{0}")?;
        out.table(&[vec!["a".into(), "b".into()], vec!["1".into(), "2\n3".into()]], true, None)?;
        out.list(&["x".into(), "".into(), "y".into()])?;
        drop(out);
        assert_eq!(c.text, "Title\n\nBody\ntext\n\na | b\n1 | 2 3\n\nx\ny");
        assert_eq!(c.texts_of("heading"), vec!["Title"]);
        assert_eq!(c.texts_of("table"), vec!["a | b\n1 | 2 3"]);
        let t = &c.elements[2];
        assert_eq!(t.parts.as_ref().map(|p| p.len()), Some(2));
        Ok(())
    }

    #[test]
    fn text_cap_is_enforced() {
        let mut c = Collected::default();
        let mut out = Out::new(&mut c, 10);
        assert!(out.paragraph("0123456789abc").is_err());
    }
}
