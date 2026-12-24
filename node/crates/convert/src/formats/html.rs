//! HTML through html5ever (the WHATWG parser) into markup5ever_rcdom:
//! main-content extraction and block structure.
//!
//! Main content is the first `<main>` (or `role="main"`), else the only
//! `<article>`, else `<body>`. Inside it, scripts, styles, templates,
//! `noscript`, SVG/MathML, forms, `nav` and `aside`, and anything `hidden`
//! or `aria-hidden` are dropped; when falling back to `<body>`, page
//! `header` and `footer` elements and the `banner` / `contentinfo` /
//! `navigation` landmarks are dropped too. No scoring of text density is
//! done: that is a known gap.

use html5ever::tendril::TendrilSink;
use markup5ever_rcdom::{Handle, NodeData, RcDom};

use crate::convert::Ctx;
use crate::emit::{CResult, Out};
use crate::outcome::Conversion;
use crate::textenc;

/// Depth below which the walker stops recursing and flattens.
const MAX_DEPTH: usize = 256;

fn meta_charset(bytes: &[u8]) -> Option<String> {
    let head = String::from_utf8_lossy(&bytes[..bytes.len().min(2048)]).to_ascii_lowercase();
    let i = head.find("charset=")?;
    let rest = head[i + 8..].trim_start_matches(['"', '\'', ' ']);
    let end = rest.find(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_')).unwrap_or(rest.len());
    let label = &rest[..end];
    (!label.is_empty()).then(|| label.to_string())
}

/// Decodes HTML bytes: BOM, then a declared meta charset, then detection.
pub(crate) fn decode_html(bytes: &[u8], conv: &mut Conversion) -> String {
    let d = if encoding_rs::Encoding::for_bom(bytes).is_some() || std::str::from_utf8(bytes).is_ok() {
        textenc::decode(bytes)
    } else if let Some(label) = meta_charset(bytes) {
        textenc::decode_declared(bytes, &label)
    } else {
        textenc::decode(bytes)
    };
    super::note_encoding(&d, conv);
    conv.text_is_source = false;
    d.text
}

/// Converts an HTML file.
pub fn convert(ctx: &Ctx, out: &mut Out) -> CResult<Conversion> {
    let mut conv = Conversion::default();
    let text = decode_html(ctx.bytes, &mut conv);
    emit_html(&text, out, true)?;
    Ok(conv)
}

fn skip_always(name: &str) -> bool {
    matches!(
        name,
        "script"
            | "style"
            | "noscript"
            | "template"
            | "svg"
            | "math"
            | "head"
            | "iframe"
            | "object"
            | "embed"
            | "canvas"
            | "form"
            | "button"
            | "select"
            | "input"
            | "textarea"
            | "nav"
            | "aside"
            | "dialog"
            | "link"
            | "meta"
    )
}

fn is_block(name: &str) -> bool {
    matches!(
        name,
        "p" | "div"
            | "section"
            | "article"
            | "main"
            | "header"
            | "footer"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "ul"
            | "ol"
            | "li"
            | "table"
            | "pre"
            | "blockquote"
            | "dl"
            | "dt"
            | "dd"
            | "figure"
            | "figcaption"
            | "hr"
            | "address"
            | "details"
            | "summary"
            | "body"
            | "center"
            | "fieldset"
            | "tr"
            | "td"
            | "th"
    )
}

/// Local name of an element node.
fn name(h: &Handle) -> Option<String> {
    match &h.data {
        NodeData::Element { name, .. } => Some(name.local.to_string()),
        _ => None,
    }
}

fn attr(h: &Handle, key: &str) -> Option<String> {
    match &h.data {
        NodeData::Element { attrs, .. } => {
            attrs.borrow().iter().find(|a| &*a.name.local == key).map(|a| a.value.to_string())
        }
        _ => None,
    }
}

fn hidden(h: &Handle) -> bool {
    attr(h, "hidden").is_some()
        || attr(h, "aria-hidden").as_deref() == Some("true")
        || attr(h, "style").is_some_and(|s| s.replace(' ', "").to_ascii_lowercase().contains("display:none"))
}

fn dropped(h: &Handle) -> bool {
    name(h).is_some_and(|n| skip_always(&n)) || hidden(h)
}

fn kids(h: &Handle) -> Vec<Handle> {
    h.children.borrow().clone()
}

/// Text of a subtree, whitespace collapsed, skipping dropped elements.
/// Iterative, so depth does not matter.
fn flat_text(root: &Handle) -> String {
    let mut s = String::new();
    let mut stack: Vec<Handle> = kids(root).into_iter().rev().collect();
    while let Some(h) = stack.pop() {
        match &h.data {
            NodeData::Text { contents } => {
                s.push_str(&contents.borrow());
                s.push(' ');
            }
            NodeData::Element { .. } if !dropped(&h) => stack.extend(kids(&h).into_iter().rev()),
            _ => {}
        }
    }
    crate::emit::one_line(&s)
}

/// The rows of `table` (not of tables nested in it) as cell texts, and
/// whether the first row is a header.
fn table_rows(table: &Handle) -> (Vec<Vec<String>>, bool) {
    let mut rows = Vec::new();
    let mut header = false;
    let mut stack: Vec<(Handle, bool)> = kids(table).into_iter().rev().map(|c| (c, false)).collect();
    while let Some((h, in_thead)) = stack.pop() {
        match name(&h).as_deref() {
            Some("tr") => {
                let cells: Vec<Handle> =
                    kids(&h).into_iter().filter(|c| matches!(name(c).as_deref(), Some("td" | "th"))).collect();
                if rows.is_empty() {
                    header = in_thead || (!cells.is_empty() && cells.iter().all(|c| name(c).as_deref() == Some("th")));
                }
                rows.push(cells.iter().map(flat_text).collect());
            }
            Some("table") => {}
            Some(n) => {
                let t = in_thead || n == "thead";
                stack.extend(kids(&h).into_iter().rev().map(|c| (c, t)));
            }
            None => {}
        }
    }
    (rows, header)
}

struct Walker {
    /// Falling back to `<body>`: drop page chrome.
    body_mode: bool,
    inline: String,
}

impl Walker {
    fn flush(&mut self, out: &mut Out) -> CResult<()> {
        if !self.inline.trim().is_empty() {
            let t = std::mem::take(&mut self.inline);
            let t: Vec<String> = t.lines().map(crate::emit::one_line).collect();
            out.paragraph(&t.join("\n"))?;
        }
        self.inline.clear();
        Ok(())
    }

    fn walk(&mut self, node: &Handle, out: &mut Out, depth: usize) -> CResult<()> {
        for child in &kids(node) {
            let el = match &child.data {
                NodeData::Text { contents } => {
                    self.inline.push_str(&contents.borrow());
                    continue;
                }
                NodeData::Element { name, .. } => name.local.to_string(),
                _ => continue,
            };
            if dropped(child) {
                continue;
            }
            let role = attr(child, "role").unwrap_or_default();
            if self.body_mode
                && (matches!(el.as_str(), "header" | "footer")
                    || matches!(role.as_str(), "banner" | "contentinfo" | "navigation" | "search"))
            {
                continue;
            }
            if depth > MAX_DEPTH {
                self.inline.push(' ');
                self.inline.push_str(&flat_text(child));
                continue;
            }
            if el == "br" {
                self.inline.push('\n');
                continue;
            }
            if !is_block(&el) {
                self.walk(child, out, depth + 1)?;
                continue;
            }
            self.flush(out)?;
            match el.as_str() {
                "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                    let level = el[1..].parse::<u8>().unwrap_or(1);
                    out.heading(level, &flat_text(child))?;
                }
                "ul" | "ol" => {
                    let items: Vec<String> =
                        kids(child).iter().filter(|c| name(c).as_deref() == Some("li")).map(flat_text).collect();
                    out.list(&items)?;
                }
                "table" => {
                    let (rows, header) = table_rows(child);
                    out.table(&rows, header, None)?;
                }
                "pre" => {
                    let mut s = String::new();
                    let mut stack = vec![child.clone()];
                    while let Some(h) = stack.pop() {
                        if let NodeData::Text { contents } = &h.data {
                            s.push_str(&contents.borrow());
                        }
                        stack.extend(kids(&h).into_iter().rev());
                    }
                    out.code(None, &s)?;
                }
                "p" | "blockquote" | "dt" | "dd" | "figcaption" | "address" | "summary" | "li" => {
                    let mut inner = Walker { body_mode: self.body_mode, inline: String::new() };
                    inner.walk(child, out, depth + 1)?;
                    inner.flush(out)?;
                }
                "hr" => {}
                _ => {
                    self.walk(child, out, depth + 1)?;
                    self.flush(out)?;
                }
            }
        }
        Ok(())
    }
}

/// Elements in document order named one of `names` (for `main`, also
/// `role="main"`); iterative.
fn select(root: &Handle, names: &[&str]) -> Vec<Handle> {
    let mut found = Vec::new();
    let mut stack = vec![root.clone()];
    while let Some(h) = stack.pop() {
        if let Some(n) = name(&h) {
            if names.contains(&n.as_str()) || (names.contains(&"main") && attr(&h, "role").as_deref() == Some("main")) {
                found.push(h.clone());
            }
        }
        stack.extend(kids(&h).into_iter().rev());
    }
    found
}

/// Emits an HTML document's content. With `main_content`, only the main
/// region is kept (see the module documentation).
pub(crate) fn emit_html(text: &str, out: &mut Out, main_content: bool) -> CResult<()> {
    let dom = html5ever::parse_document(RcDom::default(), Default::default()).one(text);
    let doc = dom.document.clone();
    let mains = select(&doc, &["main"]);
    let articles = select(&doc, &["article"]);
    let (root, body_mode) = if main_content && !mains.is_empty() {
        (mains[0].clone(), false)
    } else if main_content && articles.len() == 1 {
        (articles[0].clone(), false)
    } else {
        match select(&doc, &["body"]).first() {
            Some(b) => (b.clone(), main_content),
            None => (doc.clone(), main_content),
        }
    };
    let mut w = Walker { body_mode, inline: String::new() };
    w.walk(&root, out, 0)?;
    w.flush(out)
}
