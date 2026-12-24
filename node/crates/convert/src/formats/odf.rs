//! OpenDocument text (odt) and presentation (odp) over zip and the XML
//! tree. Spreadsheets (ods) go through calamine in [`super::sheet`].
//!
//! odt: headings with outline levels, paragraphs, lists, tables (header
//! rows marked), text boxes, footnotes and endnotes (after the body),
//! annotations (comments), master-page headers and footers (each distinct
//! text once); tracked-change records and the table of contents are not
//! repeated. odp: per slide, title as heading, text boxes, shapes, tables,
//! speaker notes.

use crate::convert::Ctx;
use crate::document::{ElementKind, Unit};
use crate::emit::{CResult, ConvertError, Out};
use crate::outcome::Conversion;

use super::xml::{self, Child, Node};
use super::zipx::Container;

fn check_encrypted(c: &mut Container) -> CResult<()> {
    if let Some(m) = c.read("META-INF/manifest.xml")? {
        let root = xml::parse(&m)?;
        let mut entries = Vec::new();
        root.find_all("file-entry", &mut entries);
        for e in entries {
            if e.attr("full-path") == Some("content.xml") && e.child("encryption-data").is_some() {
                return Err(ConvertError::encrypted("password-protected OpenDocument file"));
            }
        }
    }
    Ok(())
}

/// Things found inline that belong elsewhere in the output.
#[derive(Default)]
struct Aside {
    notes: Vec<String>,
    comments: Vec<(Option<String>, String)>,
    boxes: Vec<Node>,
}

fn inline(n: &Node, s: &mut String, aside: &mut Aside) {
    for c in &n.children {
        match c {
            Child::Text(t) => s.push_str(t),
            Child::El(e) => match e.name.as_str() {
                "s" => {
                    let k = e.attr("c").and_then(|c| c.parse::<usize>().ok()).unwrap_or(1).min(64);
                    s.push_str(&" ".repeat(k));
                }
                "tab" => s.push('\t'),
                "line-break" => s.push('\n'),
                "note" => {
                    if let Some(b) = e.child("note-body") {
                        aside.notes.push(block_text(b));
                    }
                }
                "annotation" => {
                    let who = e.child("creator").map(|c| c.text());
                    aside.comments.push((who, block_text(e)));
                }
                "annotation-end" | "bookmark" | "bookmark-start" | "bookmark-end" | "reference-mark"
                | "soft-page-break" => {}
                "frame" => {
                    if let Some(tb) = e.child("text-box") {
                        aside.boxes.push(tb.clone());
                    }
                }
                _ => inline(e, s, aside),
            },
        }
    }
}

/// All text of block content, one line per paragraph.
fn block_text(n: &Node) -> String {
    let mut lines = Vec::new();
    let mut aside = Aside::default();
    block_lines(n, &mut lines, &mut aside);
    lines.join("\n")
}

fn block_lines(n: &Node, lines: &mut Vec<String>, aside: &mut Aside) {
    for e in n.elements() {
        match e.name.as_str() {
            "p" | "h" => {
                let mut s = String::new();
                inline(e, &mut s, aside);
                if !s.trim().is_empty() {
                    lines.push(s);
                }
            }
            "table" => {
                for r in table_rows(e).0 {
                    lines.push(r.join(" | "));
                }
            }
            "tracked-changes" | "table-of-content" => {}
            _ => block_lines(e, lines, aside),
        }
    }
}

/// Rows and the number of header rows.
fn table_rows(t: &Node) -> (Vec<Vec<String>>, usize) {
    let mut rows = Vec::new();
    let mut header = 0;
    fn walk(n: &Node, rows: &mut Vec<Vec<String>>, header: &mut usize, in_header: bool) {
        for e in n.elements() {
            match e.name.as_str() {
                "table-row" => {
                    let cells: Vec<String> = e
                        .elements()
                        .filter(|c| c.name == "table-cell")
                        .map(|c| block_text(c).replace('\n', " "))
                        .collect();
                    rows.push(cells);
                    if in_header {
                        *header += 1;
                    }
                }
                "table-header-rows" => walk(e, rows, header, true),
                "table-rows" | "table-row-group" => walk(e, rows, header, in_header),
                _ => {}
            }
        }
    }
    walk(t, &mut rows, &mut header, false);
    (rows, header)
}

fn list_items(l: &Node) -> Vec<String> {
    l.elements()
        .filter(|i| i.name == "list-item" || i.name == "list-header")
        .map(|i| block_text(i).replace('\n', " "))
        .collect()
}

struct Text {
    aside: Aside,
}

impl Text {
    fn walk(&mut self, n: &Node, out: &mut Out) -> CResult<()> {
        for e in n.elements() {
            match e.name.as_str() {
                "h" | "p" => {
                    let mut s = String::new();
                    inline(e, &mut s, &mut self.aside);
                    if e.name == "h" {
                        let level = e.attr("outline-level").and_then(|l| l.parse::<u8>().ok()).unwrap_or(1);
                        out.heading(level, &s)?;
                    } else {
                        out.paragraph(&s)?;
                    }
                    for b in std::mem::take(&mut self.aside.boxes) {
                        self.walk(&b, out)?;
                    }
                }
                "list" => out.list(&list_items(e))?,
                "table" => {
                    let (rows, header) = table_rows(e);
                    out.table(&rows, header > 0, None)?;
                }
                "tracked-changes" | "table-of-content" | "sequence-decls" | "variable-decls" | "user-field-decls"
                | "forms" => {}
                _ => self.walk(e, out)?,
            }
        }
        Ok(())
    }
}

fn open<'b>(ctx: &Ctx<'b>) -> CResult<(Container<'b>, Node)> {
    let mut c = Container::open(ctx.bytes, ctx.opts.max_member_bytes)?;
    check_encrypted(&mut c)?;
    let content = xml::parse(&c.read_required("content.xml")?)?;
    Ok((c, content))
}

/// Converts an odt.
pub fn convert_odt(ctx: &Ctx, out: &mut Out) -> CResult<Conversion> {
    let (mut c, content) = open(ctx)?;
    let mut headers: Vec<(String, String)> = Vec::new();
    let mut footers: Vec<(String, String)> = Vec::new();
    if let Some(b) = c.read("styles.xml")? {
        let styles = xml::parse(&b)?;
        let mut pages = Vec::new();
        styles.find_all("master-page", &mut pages);
        for p in pages {
            for e in p.elements() {
                let (list, role) = match e.name.as_str() {
                    "header" => (&mut headers, "default"),
                    "header-left" => (&mut headers, "even"),
                    "header-first" => (&mut headers, "first"),
                    "footer" => (&mut footers, "default"),
                    "footer-left" => (&mut footers, "even"),
                    "footer-first" => (&mut footers, "first"),
                    _ => continue,
                };
                let t = block_text(e);
                if !t.trim().is_empty() && !list.iter().any(|(_, x)| *x == t) {
                    list.push((role.to_string(), t));
                }
            }
        }
    }
    for (r, t) in &headers {
        out.block_labelled(ElementKind::Header, t, Some(r))?;
    }
    let body = content
        .find("body")
        .and_then(|b| b.child("text"))
        .ok_or_else(|| ConvertError::malformed("odt without office:text"))?;
    let mut w = Text { aside: Aside::default() };
    w.walk(body, out)?;
    for n in std::mem::take(&mut w.aside.notes) {
        out.block(ElementKind::Footnote, &n)?;
    }
    for (who, t) in std::mem::take(&mut w.aside.comments) {
        out.block_labelled(ElementKind::Comment, &t, who.as_deref())?;
    }
    for (r, t) in &footers {
        out.block_labelled(ElementKind::Footer, t, Some(r))?;
    }
    Ok(Conversion::default())
}

fn odp_shapes(n: &Node, out: &mut Out) -> CResult<()> {
    for e in n.elements() {
        match e.name.as_str() {
            "frame" => {
                let class = e.attr("class");
                if matches!(class, Some("page-number" | "date-time" | "page")) {
                    continue;
                }
                if let Some(tb) = e.child("text-box") {
                    let t = block_text(tb);
                    if matches!(class, Some("title")) {
                        out.heading(1, &t)?;
                    } else {
                        out.paragraph(&t)?;
                    }
                } else if let Some(t) = e.child("table") {
                    let (rows, header) = table_rows(t);
                    out.table(&rows, header > 0, None)?;
                }
            }
            "custom-shape" | "rect" | "ellipse" | "polygon" | "line" | "connector" => out.paragraph(&block_text(e))?,
            "g" => odp_shapes(e, out)?,
            _ => {}
        }
    }
    Ok(())
}

/// Converts an odp.
pub fn convert_odp(ctx: &Ctx, out: &mut Out) -> CResult<Conversion> {
    let (_c, content) = open(ctx)?;
    let pres = content
        .find("body")
        .and_then(|b| b.child("presentation"))
        .ok_or_else(|| ConvertError::malformed("odp without office:presentation"))?;
    let mut n = 0u32;
    for page in pres.elements().filter(|p| p.name == "page") {
        n += 1;
        out.marker(ElementKind::Slide, Some(Unit::Slide(n)), page.attr("name"))?;
        odp_shapes(page, out)?;
        if let Some(notes) = page.child("notes") {
            let texts: Vec<String> = notes
                .elements()
                .filter(|f| {
                    f.name == "frame"
                        && !matches!(f.attr("class"), Some("page" | "page-number" | "date-time" | "header" | "footer"))
                })
                .filter_map(|f| f.child("text-box").map(block_text))
                .collect();
            out.block(ElementKind::SpeakerNotes, &texts.join("\n"))?;
        }
    }
    out.set_unit(None);
    Ok(Conversion { slides: Some(n), ..Default::default() })
}
