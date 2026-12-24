//! PowerPoint 2007+ (pptx): slides in presentation order, each a slide
//! marker followed by its title (heading), text frames, grouped shapes,
//! tables, chart text, speaker notes and comments, all carrying
//! `Unit::Slide(n)`.

use crate::convert::Ctx;
use crate::document::{ElementKind, Unit};
use crate::emit::{CResult, ConvertError, Out};
use crate::outcome::Conversion;

use super::xml::{self, Node};
use super::zipx::{self, Container, Rel};
use std::collections::HashMap;

/// Text of a DrawingML text body: paragraphs joined by newlines.
pub(crate) fn text_body(n: &Node) -> String {
    let mut paras = Vec::new();
    let mut ps = Vec::new();
    n.find_all("p", &mut ps);
    for p in ps {
        let mut s = String::new();
        para_text(p, &mut s);
        paras.push(s);
    }
    paras.join("\n")
}

fn para_text(n: &Node, s: &mut String) {
    for e in n.elements() {
        match e.name.as_str() {
            "t" => s.push_str(&e.text()),
            "br" => s.push('\n'),
            "pPr" | "rPr" | "endParaRPr" => {}
            _ => para_text(e, s),
        }
    }
}

fn placeholder(sp: &Node) -> Option<&str> {
    sp.elements()
        .find(|e| e.name.starts_with("nv"))
        .and_then(|nv| nv.find("ph"))
        .map(|ph| ph.attr("type").unwrap_or("body"))
}

/// Text of a chart part: title, series names, categories.
fn chart_text(root: &Node) -> String {
    let mut lines = Vec::new();
    if let Some(t) = root.find("title") {
        let s = text_body(t);
        let s = if s.trim().is_empty() { t.text() } else { s };
        if !s.trim().is_empty() {
            lines.push(s.trim().to_string());
        }
    }
    let mut sers = Vec::new();
    root.find_all("ser", &mut sers);
    let mut names = Vec::new();
    let mut cats: Vec<String> = Vec::new();
    for s in sers {
        if let Some(tx) = s.child("tx") {
            let mut vs = Vec::new();
            tx.find_all("v", &mut vs);
            let t: String =
                if vs.is_empty() { tx.text() } else { vs.iter().map(|v| v.text()).collect::<Vec<_>>().join(" ") };
            if !t.trim().is_empty() {
                names.push(t.trim().to_string());
            }
        }
        if let Some(cat) = s.child("cat") {
            let mut pts = Vec::new();
            cat.find_all("pt", &mut pts);
            for p in pts {
                let v = p.text().trim().to_string();
                if !v.is_empty() && !cats.contains(&v) {
                    cats.push(v);
                }
            }
        }
    }
    if !names.is_empty() {
        lines.push(format!("Series: {}", names.join(", ")));
    }
    if !cats.is_empty() {
        lines.push(format!("Categories: {}", cats.join(", ")));
    }
    lines.join("\n")
}

fn table(tbl: &Node) -> Vec<Vec<String>> {
    let mut rows = Vec::new();
    let mut trs = Vec::new();
    tbl.find_all("tr", &mut trs);
    for tr in trs {
        let mut tcs = Vec::new();
        tr.find_all("tc", &mut tcs);
        rows.push(tcs.into_iter().map(|tc| text_body(tc).replace('\n', " ")).collect());
    }
    rows
}

struct Slide<'a, 'b> {
    c: &'a mut Container<'b>,
    rels: HashMap<String, Rel>,
}

impl Slide<'_, '_> {
    fn shapes(&mut self, tree: &Node, out: &mut Out) -> CResult<()> {
        for e in tree.elements() {
            match e.name.as_str() {
                "sp" => {
                    let ph = placeholder(e);
                    if matches!(ph, Some("sldNum" | "dt")) {
                        continue;
                    }
                    let Some(body) = e.child("txBody") else { continue };
                    let t = text_body(body);
                    if matches!(ph, Some("title" | "ctrTitle")) {
                        out.heading(1, &t)?;
                    } else {
                        out.paragraph(&t)?;
                    }
                }
                "grpSp" => self.shapes(e, out)?,
                "graphicFrame" => {
                    if let Some(tbl) = e.find("tbl") {
                        out.table(&table(tbl), true, None)?;
                    } else if let Some(ch) = e.find("chart") {
                        let target = ch.attr("id").and_then(|id| self.rels.get(id)).map(|r| r.target.clone());
                        if let Some(t) = target {
                            if let Some(b) = self.c.read(&t)? {
                                out.block_labelled(
                                    ElementKind::Paragraph,
                                    &chart_text(&xml::parse(&b)?),
                                    Some("chart"),
                                )?;
                            }
                        }
                    }
                }
                "AlternateContent" => {
                    if let Some(choice) = e.child("Choice") {
                        self.shapes(choice, out)?;
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }
}

/// Converts a pptx.
pub fn convert(ctx: &Ctx, out: &mut Out) -> CResult<Conversion> {
    let mut c = Container::open(ctx.bytes, ctx.opts.max_member_bytes)?;
    let pres_part = zipx::rels(&mut c, "")?
        .values()
        .find(|r| r.kind == "officeDocument")
        .map(|r| r.target.clone())
        .unwrap_or_else(|| "ppt/presentation.xml".into());
    let pres = xml::parse(&c.read_required(&pres_part)?)?;
    let prels = zipx::rels(&mut c, &pres_part)?;
    let mut slides: Vec<String> = Vec::new();
    if let Some(list) = pres.find("sldIdLst") {
        for s in list.elements() {
            if let Some(r) = s.attr("id").and_then(|id| prels.get(id)) {
                slides.push(r.target.clone());
            }
        }
    }
    if slides.is_empty() {
        // No list: slides by number.
        let mut names: Vec<String> =
            c.names().into_iter().filter(|n| n.starts_with("ppt/slides/slide") && n.ends_with(".xml")).collect();
        names.sort_by_key(|n| {
            n.trim_start_matches("ppt/slides/slide").trim_end_matches(".xml").parse::<u32>().unwrap_or(u32::MAX)
        });
        slides = names;
    }
    let mut conv = Conversion::default();
    let mut n = 0u32;
    for part in &slides {
        let Some(b) = c.read(part)? else { continue };
        n += 1;
        let root = xml::parse(&b)?;
        let hidden = root.find("sld").or(Some(&root)).and_then(|s| s.attr("show")) == Some("0");
        out.marker(ElementKind::Slide, Some(Unit::Slide(n)), hidden.then_some("hidden"))?;
        let rels = zipx::rels(&mut c, part)?;
        let tree = root.find("spTree").ok_or_else(|| ConvertError::malformed(format!("{part}: no shape tree")))?;
        let mut s = Slide { c: &mut c, rels };
        s.shapes(tree, out)?;
        let rels = s.rels;
        if let Some(r) = rels.values().find(|r| r.kind == "notesSlide") {
            if let Some(b) = c.read(&r.target)? {
                let notes = xml::parse(&b)?;
                let mut sps = Vec::new();
                notes.find_all("sp", &mut sps);
                let mut texts = Vec::new();
                for sp in sps {
                    if placeholder(sp) == Some("body") {
                        if let Some(body) = sp.child("txBody") {
                            texts.push(text_body(body));
                        }
                    }
                }
                out.block(ElementKind::SpeakerNotes, &texts.join("\n"))?;
            }
        }
        for r in rels.values().filter(|r| r.kind == "comments") {
            if let Some(b) = c.read(&r.target)? {
                let root = xml::parse(&b)?;
                let mut cms = Vec::new();
                root.find_all("cm", &mut cms);
                for cm in cms {
                    let t = cm.child("text").map(|t| t.text()).unwrap_or_default();
                    out.block(ElementKind::Comment, &t)?;
                }
            }
        }
    }
    out.set_unit(None);
    conv.slides = Some(n);
    Ok(conv)
}
