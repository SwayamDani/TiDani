//! Code files without a symbol parser.
//!
//! **Seam for the `code` crate.** The tree-sitter crate (RFC 0002 §8.1,
//! §14.2) will produce, per file, one [`ElementKind::CodeBlock`] per
//! top-level symbol with `unit: Some(Unit::Symbol(qualified name))`, and code
//! between symbols (imports, module docs) as blocks without a unit. The
//! chunker needs nothing else: it treats a change of symbol as a strong break
//! (small neighbouring symbols are packed together, the chunk's `unit_ref` is
//! its first symbol) and splits an oversized symbol at lines, preferring
//! lines at the symbol's lowest indentation. Until then, [`parse`] is the
//! fallback for every language.
//!
//! The fallback: one `CodeBlock` per run of non-blank lines. The chunker
//! breaks preferably before a block whose first line is not indented, which
//! for most languages is the start of a top-level item.
//!
//! [`ElementKind::CodeBlock`]: super::ElementKind::CodeBlock

use super::{Element, ElementKind};
use std::sync::Arc;

/// Lazily splits a code file into blocks at blank lines.
pub fn parse(text: &str, language: Option<Arc<str>>) -> impl Iterator<Item = Element> + '_ {
    let bytes = text.as_bytes();
    let mut pos = 0usize;
    std::iter::from_fn(move || {
        // Skip blank lines.
        loop {
            if pos >= text.len() {
                return None;
            }
            let line_end = memchr::memchr(b'\n', &bytes[pos..]).map(|o| pos + o).unwrap_or(text.len());
            if text[pos..line_end].trim().is_empty() {
                pos = line_end + 1;
                continue;
            }
            break;
        }
        let start = pos;
        let mut end = text.len();
        loop {
            let line_end = memchr::memchr(b'\n', &bytes[pos..]).map(|o| pos + o).unwrap_or(text.len());
            if text[pos..line_end].trim().is_empty() {
                end = pos;
                break;
            }
            if line_end >= text.len() {
                break;
            }
            pos = line_end + 1;
        }
        pos = end.max(start + 1);
        let r = start..start + text[start..end].trim_end().len();
        Some(Element::new(ElementKind::CodeBlock { language: language.clone() }, r))
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn blocks() {
        let t = "use x;\n\nfn a() {\n    1\n\n    2\n}\r\n\r\n";
        let v: Vec<&str> = parse(t, None).map(|e| &t[e.span]).collect();
        assert_eq!(v, vec!["use x;", "fn a() {\n    1", "    2\n}"]);
    }
}
