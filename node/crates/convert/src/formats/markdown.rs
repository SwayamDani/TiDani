//! Markdown through pulldown-cmark's offset iterator: one element per
//! top-level block, spans into the decoded file text (the file's own bytes
//! for UTF-8), headings with their title range, list items and table rows
//! as parts.

use std::ops::Range;
use std::sync::Arc;

use pulldown_cmark::{CodeBlockKind, Event, Options as MdOptions, Parser, Tag};

use crate::convert::Ctx;
use crate::document::{Element, ElementKind};
use crate::emit::{CResult, Out};
use crate::outcome::Conversion;

/// Converts a Markdown file.
pub fn convert(ctx: &Ctx, out: &mut Out) -> CResult<Conversion> {
    let mut conv = Conversion::default();
    let d = super::decode_text(ctx, &mut conv)?;
    let base = out.pos();
    out.raw(&d.text)?;
    for mut e in elements(&d.text) {
        e.span = base + e.span.start..base + e.span.end;
        if let ElementKind::Heading { title, .. } = &mut e.kind {
            *title = base + title.start..base + title.end;
        }
        if let ElementKind::Table { header: Some(h) } = &mut e.kind {
            *h = base + h.start..base + h.end;
        }
        if let Some(parts) = &mut e.parts {
            for p in parts.iter_mut() {
                *p = base + p.start..base + p.end;
            }
        }
        out.element(e)?;
    }
    Ok(conv)
}

fn trim(text: &str, r: Range<usize>) -> Range<usize> {
    let s = &text[r.clone()];
    let start = r.start + (s.len() - s.trim_start().len());
    let end = r.start + s.trim_end().len();
    start..end.max(start)
}

/// The top-level elements of a Markdown text, in order.
pub fn elements(text: &str) -> Vec<Element> {
    let opts = MdOptions::ENABLE_TABLES
        | MdOptions::ENABLE_FOOTNOTES
        | MdOptions::ENABLE_STRIKETHROUGH
        | MdOptions::ENABLE_TASKLISTS
        | MdOptions::ENABLE_YAML_STYLE_METADATA_BLOCKS;
    let mut out = Vec::new();
    let mut depth = 0usize;
    // State of the open top-level block.
    let mut kind: Option<ElementKind> = None;
    let mut parts: Vec<Range<usize>> = Vec::new();
    let mut title: Option<Range<usize>> = None;
    let mut header: Option<Range<usize>> = None;
    for (ev, range) in Parser::new_ext(text, opts).into_offset_iter() {
        match ev {
            Event::Start(tag) => {
                if depth == 0 {
                    parts.clear();
                    title = None;
                    header = None;
                    kind = Some(match &tag {
                        Tag::Heading { level, .. } => ElementKind::Heading { level: *level as u8, title: 0..0 },
                        Tag::List(_) => ElementKind::List,
                        Tag::Table(_) => ElementKind::Table { header: None },
                        Tag::CodeBlock(k) => ElementKind::CodeBlock {
                            language: match k {
                                CodeBlockKind::Fenced(info) => info.split_whitespace().next().map(Arc::from),
                                CodeBlockKind::Indented => None,
                            },
                        },
                        Tag::FootnoteDefinition(_) => ElementKind::Footnote,
                        _ => ElementKind::Paragraph,
                    });
                } else if depth == 1 {
                    match tag {
                        Tag::Item | Tag::TableRow => parts.push(trim(text, range.clone())),
                        Tag::TableHead => {
                            let r = trim(text, range.clone());
                            header = Some(r.clone());
                            parts.push(r);
                        }
                        _ => {}
                    }
                }
                depth += 1;
            }
            Event::End(_) => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    if let Some(mut k) = kind.take() {
                        let span = trim(text, range.clone());
                        if span.is_empty() {
                            continue;
                        }
                        match &mut k {
                            ElementKind::Heading { title: t, .. } => *t = title.clone().unwrap_or(span.clone()),
                            ElementKind::Table { header: h } => *h = header.clone(),
                            _ => {}
                        }
                        let mut e = Element::new(k, span);
                        if !parts.is_empty() {
                            e.parts = Some(std::mem::take(&mut parts));
                        }
                        out.push(e);
                    }
                }
            }
            Event::Text(_) | Event::Code(_) if depth > 0 => {
                if matches!(kind, Some(ElementKind::Heading { .. })) {
                    title = Some(match title {
                        Some(t) => t.start..range.end,
                        None => range.clone(),
                    });
                }
            }
            // Top-level leaves with no tag: rules, stray HTML.
            Event::Html(_) | Event::Text(_) if depth == 0 => {
                let span = trim(text, range);
                if !span.is_empty() {
                    out.push(Element::new(ElementKind::Paragraph, span));
                }
            }
            _ => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_and_parts() {
        let t = "# OKR *review*\n\nIntro text.\n\n| Objective | Progress |\n|---|---|\n| A | 10 % |\n| B | 20 % |\n\n- one\n- two\n\n```rust\nfn x() {}\n```\n\nNote[^1].\n\n[^1]: The footnote.\n";
        let els = elements(t);
        let names: Vec<_> = els.iter().map(|e| e.kind.name()).collect();
        assert_eq!(names, vec!["heading", "paragraph", "table", "list", "code_block", "paragraph", "footnote"]);
        let ElementKind::Heading { title, .. } = &els[0].kind else { panic!() };
        assert_eq!(&t[title.clone()], "OKR *review");
        let rows: Vec<_> = els[2].parts.as_ref().unwrap().iter().map(|r| &t[r.clone()]).collect();
        assert_eq!(rows, vec!["| Objective | Progress |", "| A | 10 % |", "| B | 20 % |"]);
        let ElementKind::Table { header } = &els[2].kind else { panic!() };
        assert_eq!(header.clone().map(|h| &t[h]), Some("| Objective | Progress |"));
        assert_eq!(els[3].parts.as_ref().map(|p| p.len()), Some(2));
        let ElementKind::CodeBlock { language } = &els[4].kind else { panic!() };
        assert_eq!(language.as_deref(), Some("rust"));
    }
}
