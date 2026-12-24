//! Markdown through `pulldown-cmark` (CommonMark plus GFM tables, footnotes
//! and YAML front matter), with source offsets.
//!
//! Each top-level block becomes one element: headings (ATX and setext),
//! paragraphs, lists (top-level items as `parts`), tables (rows as `parts`,
//! the header row as `header`), fenced and indented code (language from the
//! info string), footnote definitions, and block quotes, HTML blocks and
//! front matter as paragraphs. Nested structure stays inside its top-level
//! element. Text the parser emits no event for (link reference
//! definitions, thematic breaks) is picked up by [`super::Covering`].

use super::{Element, ElementKind};
use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd};
use std::ops::Range;
use std::sync::Arc;

/// Lazily parses Markdown.
pub fn parse(text: &str) -> MarkdownParser<'_> {
    let opts = Options::ENABLE_TABLES
        | Options::ENABLE_FOOTNOTES
        | Options::ENABLE_YAML_STYLE_METADATA_BLOCKS
        | Options::ENABLE_STRIKETHROUGH;
    MarkdownParser { text, events: Parser::new_ext(text, opts).into_offset_iter() }
}

/// Iterator returned by [`parse`].
pub struct MarkdownParser<'a> {
    text: &'a str,
    events: pulldown_cmark::OffsetIter<'a, pulldown_cmark::DefaultBrokenLinkCallback>,
}

/// The heading's text without `#` markers or the setext underline.
fn heading_title(text: &str, span: Range<usize>) -> Range<usize> {
    let s = &text[span.clone()];
    let trimmed = s.trim_end();
    if let Some(nl) = trimmed.rfind('\n') {
        let last = trimmed[nl + 1..].trim();
        if !last.is_empty() && last.chars().all(|c| c == '=' || c == '-') {
            return crate::segment::trim(text, span.start..span.start + nl);
        }
    }
    let first_line_end = s.find('\n').unwrap_or(s.len());
    let line = &s[..first_line_end];
    let lead = line.len() - line.trim_start().len();
    let after_hashes = line[lead..].trim_start_matches('#');
    let start = span.start + (line.len() - after_hashes.len());
    let mut body = after_hashes.trim_end();
    // Closing sequence: spaces then #s.
    let without = body.trim_end_matches('#');
    if without.len() < body.len() && (without.is_empty() || without.ends_with([' ', '\t'])) {
        body = without.trim_end();
    }
    crate::segment::trim(text, start..start + body.len())
}

impl Iterator for MarkdownParser<'_> {
    type Item = Element;

    fn next(&mut self) -> Option<Element> {
        loop {
            let (event, span) = self.events.next()?;
            let Event::Start(tag) = event else {
                // Top-level events that are not blocks (Rule, stray HTML):
                // leave them to Covering.
                continue;
            };
            let mut kind = match &tag {
                Tag::Heading { level, .. } => {
                    ElementKind::Heading { level: *level as u8, title: heading_title(self.text, span.clone()) }
                }
                Tag::List(_) => ElementKind::List,
                Tag::Table(_) => ElementKind::Table { header: None },
                Tag::CodeBlock(CodeBlockKind::Fenced(info)) => ElementKind::CodeBlock {
                    language: info.split_whitespace().next().filter(|l| !l.is_empty()).map(Arc::from),
                },
                Tag::CodeBlock(CodeBlockKind::Indented) => ElementKind::CodeBlock { language: None },
                Tag::FootnoteDefinition(_) => ElementKind::Footnote,
                _ => ElementKind::Paragraph,
            };
            // Walk to the matching end, collecting list items and table rows.
            let mut parts: Vec<Range<usize>> = Vec::new();
            let mut header = None;
            let mut depth = 1usize;
            for (ev, r) in self.events.by_ref() {
                match ev {
                    Event::Start(t) => {
                        if depth == 1 {
                            match t {
                                Tag::Item | Tag::TableRow => parts.push(r.clone()),
                                Tag::TableHead => {
                                    header = Some(r.clone());
                                    parts.push(r.clone());
                                }
                                _ => {}
                            }
                        }
                        depth += 1;
                    }
                    Event::End(e) => {
                        depth -= 1;
                        if depth == 0 {
                            debug_assert!(matches!(e, TagEnd::Heading(_)) || true);
                            break;
                        }
                    }
                    _ => {}
                }
            }
            if let ElementKind::Table { header: h } = &mut kind {
                *h = header.map(|r| crate::segment::trim(self.text, r));
            }
            let span = crate::segment::trim(self.text, span);
            let parts = if parts.is_empty() {
                None
            } else {
                Some(parts.into_iter().map(|p| crate::segment::trim(self.text, p)).filter(|p| !p.is_empty()).collect())
            };
            return Some(Element { kind, span, unit: None, parts, label: None });
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::document::Covering;

    #[test]
    fn structure() {
        let t = "---\ntitle: x\n---\n\n# Top #\n\nIntro para.\n\n## Sub\n\n- a\n- b\n  - nested\n\n| h1 | h2 |\n|----|----|\n| 1  | 2  |\n| 3  | 4  |\n\n```rust\nfn main() {}\n```\n\n[ref]: http://example.com\n\nSetext\n------\n\nNote[^1].\n\n[^1]: The note.\n";
        let els: Vec<Element> = Covering::new(t, parse(t)).collect();
        let show: Vec<(String, &str)> =
            els.iter().map(|e| (format!("{:?}", std::mem::discriminant(&e.kind)), &t[e.span.clone()])).collect();
        let texts: Vec<&str> = show.iter().map(|s| s.1).collect();
        assert!(texts.contains(&"Intro para."), "{texts:?}");
        assert!(texts.contains(&"[ref]: http://example.com"), "{texts:?}");
        let h: Vec<(u8, &str)> = els
            .iter()
            .filter_map(|e| match &e.kind {
                ElementKind::Heading { level, title } => Some((*level, &t[title.clone()])),
                _ => None,
            })
            .collect();
        assert_eq!(h, vec![(1, "Top"), (2, "Sub"), (2, "Setext")]);
        let list = els.iter().find(|e| e.kind == ElementKind::List).unwrap();
        let items: Vec<&str> = list.parts.as_ref().unwrap().iter().map(|r| &t[r.clone()]).collect();
        assert_eq!(items, vec!["- a", "- b\n  - nested"]);
        let table = els.iter().find(|e| matches!(e.kind, ElementKind::Table { .. })).unwrap();
        let rows: Vec<&str> = table.parts.as_ref().unwrap().iter().map(|r| &t[r.clone()]).collect();
        assert_eq!(rows[0], "| h1 | h2 |");
        assert_eq!(rows.last().copied(), Some("| 3  | 4  |"));
        let ElementKind::Table { header: Some(h) } = &table.kind else { panic!() };
        assert_eq!(&t[h.clone()], "| h1 | h2 |");
        let code = els.iter().find(|e| matches!(e.kind, ElementKind::CodeBlock { .. })).unwrap();
        assert_eq!(code.kind, ElementKind::CodeBlock { language: Some(Arc::from("rust")) });
        assert!(els.iter().any(|e| e.kind == ElementKind::Footnote));
    }
}
