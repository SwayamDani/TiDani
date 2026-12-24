//! Plain text, code, data and logs: decode, then paragraphs at blank lines
//! and form feeds as page breaks. The converted text is the decoded text
//! verbatim, so spans of UTF-8 files are file offsets. Finer structure
//! (lists, simple tables, underlined headings) is `ingest::document::text`'s
//! job over the same text.

use std::sync::Arc;

use crate::convert::Ctx;
use crate::document::{Element, ElementKind, Unit};
use crate::emit::{CResult, Out};
use crate::outcome::Conversion;
use crate::registry::FormatId;

/// Converts a text file.
pub fn convert(ctx: &Ctx, out: &mut Out) -> CResult<Conversion> {
    let mut conv = Conversion::default();
    let d = super::decode_text(ctx, &mut conv)?;
    let code = ctx.detection.format == Some(FormatId::Code);
    let language: Option<Arc<str>> = ctx.detection.language.map(Arc::from);
    let kind = || {
        if code {
            ElementKind::CodeBlock { language: language.clone() }
        } else {
            ElementKind::Paragraph
        }
    };
    let pages = emit_paragraphs(&d.text, out, kind)?;
    if pages > 1 {
        conv.pages = Some(pages);
    }
    Ok(conv)
}

/// Writes `text` verbatim and emits one element per blank-line-separated
/// block, with page breaks at form feeds. Returns the page count.
pub(crate) fn emit_paragraphs(text: &str, out: &mut Out, kind: impl Fn() -> ElementKind) -> CResult<u32> {
    let base = out.pos();
    out.raw(text)?;
    let paged = text.contains('\u{000C}');
    let mut page = 1u32;
    if paged {
        let mut e = Element::new(ElementKind::PageBreak, base..base);
        e.unit = Some(Unit::Page(1));
        out.element(e)?;
    }
    let unit = |p: u32| paged.then_some(Unit::Page(p));
    let mut start: Option<usize> = None;
    let mut end = 0usize;
    let mut pos = 0usize;
    let flush = |start: &mut Option<usize>, end: usize, page: u32, out: &mut Out| -> CResult<()> {
        if let Some(s) = start.take() {
            let mut e = Element::new(kind(), base + s..base + end);
            e.unit = unit(page);
            out.element(e)?;
        }
        Ok(())
    };
    for line in text.split_inclusive('\n') {
        let mut rest = line;
        let mut lpos = pos;
        // Form feeds split a line into pages.
        while let Some(ff) = rest.find('\u{000C}') {
            let before = &rest[..ff];
            if !before.trim().is_empty() {
                let s = lpos + (before.len() - before.trim_start().len());
                start.get_or_insert(s);
                end = lpos + before.trim_end().len();
            }
            flush(&mut start, end, page, out)?;
            page += 1;
            let at = base + lpos + ff + 1;
            let mut e = Element::new(ElementKind::PageBreak, at..at);
            e.unit = Some(Unit::Page(page));
            out.element(e)?;
            lpos += ff + 1;
            rest = &rest[ff + 1..];
        }
        if rest.trim().is_empty() {
            flush(&mut start, end, page, out)?;
        } else {
            let s = lpos + (rest.len() - rest.trim_start().len());
            start.get_or_insert(s);
            end = lpos + rest.trim_end().len();
        }
        pos += line.len();
    }
    flush(&mut start, end, page, out)?;
    Ok(page)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::emit::Collected;

    #[test]
    fn paragraphs_and_pages() {
        let text = "  One\nline two\n\n\nThree\u{000C}Four\n\n five ";
        let mut c = Collected::default();
        let mut out = Out::new(&mut c, 1 << 20);
        assert_eq!(emit_paragraphs(text, &mut out, || ElementKind::Paragraph).unwrap(), 2);
        drop(out);
        assert_eq!(c.text, text);
        assert_eq!(c.texts_of("paragraph"), vec!["One\nline two", "Three", "Four", "five"]);
        let units: Vec<_> = c.elements.iter().map(|e| e.unit.clone()).collect();
        assert_eq!(units.last().cloned().flatten(), Some(Unit::Page(2)));
        assert_eq!(c.of_kind("page_break").count(), 2);
    }
}
