//! Word 2007+ (docx) over zip and the XML tree.
//!
//! Order of the converted text: headers (each distinct text once), body,
//! footnotes, endnotes, comments, footers. In the body: headings by style
//! (name `heading N` / `Title`, or an outline level), list paragraphs grouped
//! into list elements, tables with one part per row (a nested table's text
//! appears once, inside its cell), content controls and custom XML unwrapped,
//! text boxes once (the `mc:Choice` branch, never the VML `mc:Fallback`
//! copy), tracked insertions kept and deletions dropped, field codes dropped
//! (their results kept).

use std::collections::HashMap;

use crate::convert::Ctx;
use crate::document::ElementKind;
use crate::emit::{one_line, CResult, ConvertError, Out};
use crate::outcome::Conversion;

use super::xml::{self, Child, Node};
use super::zipx::{self, Container};

/// Paragraph style facts.
#[derive(Debug, Default, Clone)]
pub(crate) struct Styles {
    /// styleId → heading level.
    heading: HashMap<String, u8>,
    /// styleIds that are list styles by name.
    list: Vec<String>,
}

fn styles(root: &Node) -> Styles {
    let mut s = Styles::default();
    let mut all = Vec::new();
    root.find_all("style", &mut all);
    for st in all {
        let Some(id) = st.attr("styleId") else { continue };
        let name = st.child("name").and_then(|n| n.attr("val")).unwrap_or(id).to_ascii_lowercase();
        let outline = st
            .child("pPr")
            .and_then(|p| p.child("outlineLvl"))
            .and_then(|o| o.attr("val"))
            .and_then(|v| v.parse::<u8>().ok());
        let level = if name == "title" {
            Some(1)
        } else if let Some(n) = name.strip_prefix("heading ").and_then(|n| n.trim().parse::<u8>().ok()) {
            Some(n)
        } else {
            outline.filter(|&l| l < 9).map(|l| l + 1)
        };
        if let Some(l) = level {
            s.heading.insert(id.to_string(), l.clamp(1, 6));
        }
        if name.starts_with("list") {
            s.list.push(id.to_string());
        }
    }
    s
}

/// What a paragraph is.
enum Para {
    Heading(u8, String),
    ListItem(String),
    Text(String),
}

/// Collects a paragraph's text; text boxes found inside go to `boxes`.
fn run_text<'a>(n: &'a Node, out: &mut String, boxes: &mut Vec<&'a Node>) {
    for c in &n.children {
        match c {
            Child::Text(t) => {
                if n.name == "t" {
                    out.push_str(t);
                }
            }
            Child::El(e) => match e.name.as_str() {
                "t" => run_text(e, out, boxes),
                "tab" | "ptab" => out.push('\t'),
                "br" | "cr" => out.push('\n'),
                "noBreakHyphen" => out.push('-'),
                "delText" | "instrText" | "del" | "moveFrom" | "rPr" | "pPr" | "Fallback" => {}
                "txbxContent" => boxes.push(e),
                _ => run_text(e, out, boxes),
            },
        }
    }
}

fn para<'a>(p: &'a Node, st: &Styles) -> (Para, Vec<&'a Node>) {
    let mut text = String::new();
    let mut boxes = Vec::new();
    run_text(p, &mut text, &mut boxes);
    let ppr = p.child("pPr");
    let style = ppr.and_then(|x| x.child("pStyle")).and_then(|s| s.attr("val"));
    let outline = ppr
        .and_then(|x| x.child("outlineLvl"))
        .and_then(|o| o.attr("val"))
        .and_then(|v| v.parse::<u8>().ok())
        .filter(|&l| l < 9);
    let numbered = ppr.and_then(|x| x.child("numPr")).is_some();
    let kind = if let Some(l) = style.and_then(|s| st.heading.get(s)) {
        Para::Heading(*l, text)
    } else if let Some(l) = outline {
        Para::Heading((l + 1).min(6), text)
    } else if numbered || style.is_some_and(|s| st.list.iter().any(|x| x == s)) {
        Para::ListItem(text)
    } else {
        Para::Text(text)
    };
    (kind, boxes)
}

/// The text of block content (paragraphs and tables below `n`), one line
/// per paragraph; table rows become `a | b` lines.
pub(crate) fn blocks_text(n: &Node, st: &Styles) -> String {
    let mut lines = Vec::new();
    block_lines(n, st, &mut lines);
    lines.join("\n")
}

fn block_lines(n: &Node, st: &Styles, lines: &mut Vec<String>) {
    for e in n.elements() {
        match e.name.as_str() {
            "p" => {
                let (k, boxes) = para(e, st);
                let (Para::Heading(_, t) | Para::ListItem(t) | Para::Text(t)) = k;
                if !t.trim().is_empty() {
                    lines.push(t);
                }
                for b in boxes {
                    block_lines(b, st, lines);
                }
            }
            "tbl" => {
                for row in table_rows(e, st) {
                    lines.push(row.join(" | "));
                }
            }
            "Fallback" | "sectPr" | "pPr" | "rPr" => {}
            _ => block_lines(e, st, lines),
        }
    }
}

/// A table's rows as cell texts; nested tables are flattened into their
/// cell (rows separated by "; ").
fn table_rows(tbl: &Node, st: &Styles) -> Vec<Vec<String>> {
    let mut rows = Vec::new();
    let mut trs = Vec::new();
    tbl.find_all("tr", &mut trs);
    for tr in trs {
        let mut cells = Vec::new();
        let mut tcs = Vec::new();
        tr.find_all("tc", &mut tcs);
        for tc in tcs {
            let mut parts = Vec::new();
            cell_parts(tc, st, &mut parts);
            cells.push(one_line(&parts.join(" ")));
        }
        rows.push(cells);
    }
    rows
}

fn cell_parts(n: &Node, st: &Styles, parts: &mut Vec<String>) {
    for e in n.elements() {
        match e.name.as_str() {
            "tbl" => {
                let nested: Vec<String> = table_rows(e, st).into_iter().map(|r| r.join(", ")).collect();
                parts.push(nested.join("; "));
            }
            "p" => {
                let (k, boxes) = para(e, st);
                let (Para::Heading(_, t) | Para::ListItem(t) | Para::Text(t)) = k;
                parts.push(t);
                for b in boxes {
                    cell_parts(b, st, parts);
                }
            }
            "tcPr" | "Fallback" => {}
            _ => cell_parts(e, st, parts),
        }
    }
}

fn is_header_table(tbl: &Node) -> bool {
    tbl.find("tr")
        .and_then(|tr| tr.child("trPr"))
        .is_some_and(|p| p.child("tblHeader").is_some_and(|h| h.attr("val").is_none_or(|v| v != "0" && v != "false")))
}

/// Walks body-level content, writing elements.
struct Body<'s> {
    st: &'s Styles,
    list: Vec<String>,
}

impl Body<'_> {
    fn flush_list(&mut self, out: &mut Out) -> CResult<()> {
        if !self.list.is_empty() {
            out.list(&std::mem::take(&mut self.list))?;
        }
        Ok(())
    }

    fn walk(&mut self, n: &Node, out: &mut Out) -> CResult<()> {
        for e in n.elements() {
            match e.name.as_str() {
                "p" => {
                    let (k, boxes) = para(e, self.st);
                    match k {
                        Para::ListItem(t) => {
                            if !t.trim().is_empty() {
                                self.list.push(t);
                            }
                        }
                        Para::Heading(l, t) => {
                            self.flush_list(out)?;
                            out.heading(l, &t)?;
                        }
                        Para::Text(t) => {
                            self.flush_list(out)?;
                            out.paragraph(&t)?;
                        }
                    }
                    for b in boxes {
                        self.flush_list(out)?;
                        self.walk(b, out)?;
                    }
                }
                "tbl" => {
                    self.flush_list(out)?;
                    out.table(&table_rows(e, self.st), is_header_table(e), None)?;
                }
                "sectPr" | "Fallback" | "pPr" | "rPr" | "tblPr" | "tblGrid" | "sdtPr" | "sdtEndPr" => {}
                _ => self.walk(e, out)?,
            }
        }
        Ok(())
    }
}

fn main_part(c: &mut Container) -> CResult<String> {
    let root_rels = zipx::rels(c, "")?;
    if let Some(r) = root_rels.values().find(|r| r.kind == "officeDocument") {
        if c.has(&r.target) {
            return Ok(r.target.clone());
        }
    }
    Ok("word/document.xml".into())
}

/// Converts a docx.
pub fn convert(ctx: &Ctx, out: &mut Out) -> CResult<Conversion> {
    let mut c = Container::open(ctx.bytes, ctx.opts.max_member_bytes)?;
    let main = main_part(&mut c)?;
    let doc = xml::parse(&c.read_required(&main)?)?;
    let st = match c.read("word/styles.xml")? {
        Some(b) => styles(&xml::parse(&b)?),
        None => Styles::default(),
    };
    let rels = zipx::rels(&mut c, &main)?;
    let mut conv = Conversion::default();

    // Headers and footers, in the order the sections reference them, each
    // distinct text once.
    let mut refs: Vec<(&str, String, String)> = Vec::new(); // (kind, type, part)
    let mut sects = Vec::new();
    doc.find_all("sectPr", &mut sects);
    for s in &sects {
        for r in s.elements() {
            let kind = match r.name.as_str() {
                "headerReference" => "header",
                "footerReference" => "footer",
                _ => continue,
            };
            if let Some(rel) = r.attr("id").and_then(|id| rels.get(id)) {
                refs.push((kind, r.attr("type").unwrap_or("default").to_string(), rel.target.clone()));
            }
        }
    }
    for rel in rels.values() {
        if !rel.external
            && (rel.kind == "header" || rel.kind == "footer")
            && !refs.iter().any(|(_, _, p)| *p == rel.target)
        {
            refs.push((if rel.kind == "header" { "header" } else { "footer" }, "default".into(), rel.target.clone()));
        }
    }
    let mut headers: Vec<(String, String)> = Vec::new();
    let mut footers: Vec<(String, String)> = Vec::new();
    for (kind, ty, part) in &refs {
        let Some(b) = c.read(part)? else { continue };
        let t = blocks_text(&xml::parse(&b)?, &st);
        if t.trim().is_empty() {
            continue;
        }
        let list = if *kind == "header" { &mut headers } else { &mut footers };
        if !list.iter().any(|(_, x)| *x == t) {
            list.push((ty.clone(), t));
        }
    }
    for (ty, t) in &headers {
        out.block_labelled(ElementKind::Header, t, Some(ty))?;
    }

    let body = doc.find("body").ok_or_else(|| ConvertError::malformed("docx without a body"))?;
    let mut w = Body { st: &st, list: Vec::new() };
    w.walk(body, out)?;
    w.flush_list(out)?;

    for (part, item, kind) in [
        ("word/footnotes.xml", "footnote", ElementKind::Footnote),
        ("word/endnotes.xml", "endnote", ElementKind::Footnote),
    ] {
        let target = rels
            .values()
            .find(|r| r.target.ends_with(part.rsplit('/').next().unwrap_or(part)))
            .map(|r| r.target.clone())
            .unwrap_or_else(|| part.to_string());
        let Some(b) = c.read(&target)? else { continue };
        let root = xml::parse(&b)?;
        let mut notes = Vec::new();
        root.find_all(item, &mut notes);
        for n in notes {
            if matches!(n.attr("type"), Some("separator" | "continuationSeparator" | "continuationNotice")) {
                continue;
            }
            out.block(kind.clone(), &blocks_text(n, &st))?;
        }
    }
    if let Some(b) = c.read("word/comments.xml")? {
        let root = xml::parse(&b)?;
        let mut cs = Vec::new();
        root.find_all("comment", &mut cs);
        for cm in cs {
            out.block_labelled(ElementKind::Comment, &blocks_text(cm, &st), cm.attr("author"))?;
        }
    }
    for (ty, t) in &footers {
        out.block_labelled(ElementKind::Footer, t, Some(ty))?;
    }
    if out.elements() == 0 {
        conv.warnings.push("document has no text".into());
    }
    Ok(conv)
}
