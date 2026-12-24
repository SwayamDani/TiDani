//! Plain text: blocks at blank lines, classified conservatively.
//!
//! - A form feed (`\f`, what `pdftotext` and print spoolers put between
//!   pages) is a page break; when a text has any, its elements carry
//!   `Unit::Page`.
//! - A block of one short line followed by a line of `=` or `-` is a heading
//!   (level 1 or 2), as in Markdown's setext style.
//! - A block of one line, at most 80 characters, without sentence
//!   punctuation at its end, is a heading if it is in capitals (`RESULTS`) or
//!   numbered (`2.3 Method`, level = depth of the number).
//! - A block of two or more lines that all have the same number (at least
//!   one) of tabs, or that all start with `|`, is a table, one row per line.
//! - A block whose first line starts with a list marker (`-`, `*`, `+`, `•`,
//!   `1.`, `a)`) and whose other lines are markers or indented
//!   continuations is a list.
//! - Everything else is a paragraph. Hard-wrapped lines stay in one
//!   paragraph.

use super::{Element, ElementKind, Unit};
use crate::segment::lines;
use std::ops::Range;

/// Lazily parses plain text.
pub fn parse(text: &str) -> TextParser<'_> {
    TextParser { text, pos: 0, page: if memchr::memchr(0x0c, text.as_bytes()).is_some() { Some(1) } else { None } }
}

/// Iterator returned by [`parse`].
pub struct TextParser<'a> {
    text: &'a str,
    pos: usize,
    page: Option<u32>,
}

/// Byte length of a list marker at the start of `line` (after indentation),
/// including the following space, or `None`.
pub fn list_marker_len(line: &str) -> Option<usize> {
    let t = line.trim_start();
    let indent = line.len() - t.len();
    let mut chars = t.char_indices();
    let (_, c) = chars.next()?;
    if matches!(c, '-' | '*' | '+' | '•' | '·' | '‣' | '◦') {
        let rest = &t[c.len_utf8()..];
        return rest.starts_with([' ', '\t']).then(|| indent + c.len_utf8() + 1);
    }
    // "12." "3)" "a." "B)"
    let bytes = t.as_bytes();
    let mut n = 0;
    while n < bytes.len() && n < 3 && bytes[n].is_ascii_digit() {
        n += 1;
    }
    if n == 0 && !bytes.is_empty() && bytes[0].is_ascii_alphabetic() {
        n = 1;
    }
    if n == 0 || n >= bytes.len() {
        return None;
    }
    if (bytes[n] == b'.' || bytes[n] == b')') && n + 1 < bytes.len() && (bytes[n + 1] == b' ' || bytes[n + 1] == b'\t')
    {
        // A lone letter followed by "." is too often an initial ("J. Smith").
        if bytes[0].is_ascii_alphabetic() && bytes[n] == b'.' {
            return None;
        }
        return Some(indent + n + 2);
    }
    None
}

/// The items of a list block: each starts at a line with a list marker and
/// runs to the next one. Used by the chunker for lists without `parts`.
pub fn list_items(text: &str, range: Range<usize>) -> impl Iterator<Item = Range<usize>> + '_ {
    let mut ls = lines(text, range).peekable();
    std::iter::from_fn(move || {
        let first = ls.next()?;
        let mut end = first.end;
        while let Some(next) = ls.peek() {
            if list_marker_len(&text[next.clone()]).is_some() {
                break;
            }
            end = next.end;
            ls.next();
        }
        Some(crate::segment::trim(text, first.start..end))
    })
}

fn is_rule(line: &str, ch: char) -> bool {
    let t = line.trim();
    t.len() >= 3 && t.chars().all(|c| c == ch)
}

fn heading_level(line: &str) -> Option<u8> {
    let t = line.trim();
    if t.is_empty() || t.chars().count() > 80 {
        return None;
    }
    let last = t.chars().last()?;
    if matches!(last, '.' | ',' | ';' | ':' | '!' | '?' | '。' | '，') {
        return None;
    }
    // Numbered: "2", "2.3", "2.3.1" then a space then a capitalised word.
    let num_end = t.char_indices().find(|&(_, c)| !(c.is_ascii_digit() || c == '.')).map(|(i, _)| i).unwrap_or(t.len());
    let num = t[..num_end].trim_end_matches('.');
    if !num.is_empty() && num.split('.').all(|p| !p.is_empty() && p.len() <= 2) && t[num_end..].starts_with(' ') {
        let rest = t[num_end..].trim_start();
        if rest.chars().next().is_some_and(|c| c.is_uppercase()) {
            return Some(num.split('.').count().min(6) as u8);
        }
    }
    let letters: Vec<char> = t.chars().filter(|c| c.is_alphabetic()).collect();
    if letters.len() >= 3 && letters.iter().all(|c| c.is_uppercase()) {
        return Some(1);
    }
    None
}

impl TextParser<'_> {
    /// Classifies the block `start..end` (non-blank lines, no form feed).
    fn classify(&self, start: usize, end: usize) -> Element {
        let text = self.text;
        let mut ls = lines(text, start..end);
        let first = ls.next().unwrap_or(start..end);
        let second = ls.next();
        let unit = self.page.map(Unit::Page);
        let el = |kind, span| Element { kind, span, unit: unit.clone(), parts: None, label: None };
        let first_line = &text[first.clone()];

        if let Some(second) = &second {
            let s = &text[second.clone()];
            if ls.next().is_none() && first_line.trim().chars().count() <= 80 && (is_rule(s, '=') || is_rule(s, '-')) {
                {
                    let level = if is_rule(s, '=') { 1 } else { 2 };
                    let title = crate::segment::trim(text, first.clone());
                    return el(ElementKind::Heading { level, title }, start..second.end);
                }
            }
        } else if let Some(level) = heading_level(first_line) {
            let title = crate::segment::trim(text, first.clone());
            return el(ElementKind::Heading { level, title: title.clone() }, title);
        }

        if second.is_some() {
            let tabs = first_line.matches('\t').count();
            let all = || lines(text, start..end).map(|r| &text[r]);
            if tabs > 0 && all().all(|l| l.matches('\t').count() == tabs) {
                return el(ElementKind::Table { header: None }, start..end);
            }
            if all().all(|l| l.trim_start().starts_with('|')) {
                return el(ElementKind::Table { header: None }, start..end);
            }
        }
        if list_marker_len(first_line).is_some()
            && lines(text, start..end).all(|r| {
                let l = &text[r];
                list_marker_len(l).is_some() || l.starts_with([' ', '\t'])
            })
        {
            return el(ElementKind::List, start..end);
        }
        el(ElementKind::Paragraph, start..end)
    }
}

impl Iterator for TextParser<'_> {
    type Item = Element;

    fn next(&mut self) -> Option<Element> {
        let text = self.text;
        let bytes = text.as_bytes();
        // Skip blank lines and handle form feeds between blocks.
        loop {
            if self.pos >= text.len() {
                return None;
            }
            let c = bytes[self.pos];
            if c == 0x0c {
                let at = self.pos;
                self.pos += 1;
                let page = self.page.map(|p| p + 1);
                self.page = page;
                return Some(Element {
                    kind: ElementKind::PageBreak,
                    span: at..at,
                    unit: page.map(Unit::Page),
                    parts: None,
                    label: None,
                });
            }
            if c.is_ascii_whitespace() {
                self.pos += 1;
                continue;
            }
            break;
        }
        // The block runs to a blank line, a form feed or the end.
        let start = self.pos;
        let mut line_start = start;
        let mut end = text.len();
        loop {
            let nl = memchr::memchr2(b'\n', 0x0c, &bytes[line_start..]).map(|o| line_start + o);
            match nl {
                None => break,
                Some(i) if bytes[i] == 0x0c => {
                    end = i;
                    break;
                }
                Some(i) => {
                    let next = i + 1;
                    let rest_line_end =
                        memchr::memchr2(b'\n', 0x0c, &bytes[next..]).map(|o| next + o).unwrap_or(text.len());
                    if text[next..rest_line_end].trim().is_empty() {
                        end = i;
                        break;
                    }
                    line_start = next;
                }
            }
        }
        // Trim the block's trailing whitespace (keeps `\r` out of spans).
        let block = crate::segment::trim(text, start..end);
        self.pos = end.max(start + 1);
        Some(self.classify(block.start, block.end))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::document::Covering;

    fn parse_all(t: &str) -> Vec<(ElementKind, &str, Option<Unit>)> {
        Covering::new(t, parse(t)).map(|e| (e.kind.clone(), &t[e.span.clone()], e.unit.clone())).collect()
    }

    #[test]
    fn blocks_headings_lists_tables() {
        let t = "INTRODUCTION\n\nSome prose that\nwraps.\n\n- one\n- two\n  more\n\na\tb\nc\td\n\nTitle\n=====\n\n2.1 Method\n";
        let got = parse_all(t);
        let kinds: Vec<_> = got.iter().map(|g| (&g.0, g.1)).collect();
        assert!(matches!(kinds[0].0, ElementKind::Heading { level: 1, .. }));
        assert_eq!(kinds[1], (&ElementKind::Paragraph, "Some prose that\nwraps."));
        assert_eq!(kinds[2], (&ElementKind::List, "- one\n- two\n  more"));
        assert_eq!(kinds[3], (&ElementKind::Table { header: None }, "a\tb\nc\td"));
        assert!(matches!(kinds[4].0, ElementKind::Heading { level: 1, .. }));
        assert_eq!(kinds[4].1, "Title\n=====");
        assert!(matches!(kinds[5].0, ElementKind::Heading { level: 2, .. }));
        let start = t.find("- one").unwrap();
        let end = t.find("more").unwrap() + 4;
        let items: Vec<_> = list_items(t, start..end).map(|r| &t[r]).collect();
        assert_eq!(items, vec!["- one", "- two\n  more"]);
    }

    #[test]
    fn crlf_and_pages() {
        let t = "Page one text.\r\n\r\nMore.\r\n\x0cPage two.\r\n";
        let got = parse_all(t);
        assert_eq!(got[0].1, "Page one text.");
        assert_eq!(got[0].2, Some(Unit::Page(1)));
        assert_eq!(got[1].1, "More.");
        assert_eq!(got[2].0, ElementKind::PageBreak);
        assert_eq!(got[3].1, "Page two.");
        assert_eq!(got[3].2, Some(Unit::Page(2)));
    }

    #[test]
    fn markers() {
        assert_eq!(list_marker_len("- x"), Some(2));
        assert_eq!(list_marker_len("  12. x"), Some(6));
        assert_eq!(list_marker_len("J. Smith"), None);
        assert_eq!(list_marker_len("a) x"), Some(3));
        assert_eq!(list_marker_len("-x"), None);
        assert_eq!(list_marker_len("2023 was"), None);
    }
}
