//! PDF: the text layer through pdf-extract (fonts, encodings, ToUnicode
//! maps) over lopdf, with layout analysis done here on the positioned
//! glyphs pdf-extract reports.
//!
//! Per page: glyphs become segments (runs on one baseline without a wide
//! gap), segments are ordered by a recursive XY cut (a horizontal cut at
//! any band that is empty across the region; a vertical cut at a gutter
//! only when both sides read as prose, so tables are read row by row),
//! lines are grouped into paragraphs at wide line gaps, larger-type short
//! lines become headings, and runs of aligned multi-cell lines become table
//! elements. Lines in the top and bottom margins that repeat (digits
//! ignored) on at least half the pages are removed from the pages and kept
//! once as header/footer elements. Pages with images and no text are
//! reported; a document with no text at all is skipped as "no text layer".
//! Encrypted files open when the user password is empty; otherwise they
//! are skipped as encrypted.
//!
//! Each page is extracted under `catch_unwind`: pdf-extract panics on some
//! malformed input, and one bad page then costs that page, not the file.

use std::collections::HashMap;
use std::panic::{catch_unwind, AssertUnwindSafe};

use lopdf::Document;
use pdf_extract::{MediaBox, OutputDev, OutputError, Transform};

use crate::convert::Ctx;
use crate::document::{ElementKind, Unit};
use crate::emit::{CResult, ConvertError, Out};
use crate::outcome::{Conversion, SkipReason};

#[derive(Debug, Clone)]
struct Glyph {
    x: f64,
    y: f64,
    adv: f64,
    size: f64,
    ch: String,
}

#[derive(Default)]
struct Collector {
    pages: HashMap<u32, (f64, f64, Vec<Glyph>)>,
    current: u32,
    height: f64,
    width: f64,
    glyphs: Vec<Glyph>,
    cap: usize,
}

impl OutputDev for Collector {
    fn begin_page(
        &mut self,
        page_num: u32,
        media_box: &MediaBox,
        _: Option<(f64, f64, f64, f64)>,
    ) -> Result<(), OutputError> {
        self.current = page_num;
        self.height = media_box.ury;
        self.width = media_box.urx - media_box.llx;
        self.glyphs.clear();
        Ok(())
    }
    fn end_page(&mut self) -> Result<(), OutputError> {
        let g = std::mem::take(&mut self.glyphs);
        self.pages.insert(self.current, (self.width, self.height, g));
        Ok(())
    }
    fn output_character(
        &mut self,
        trm: &Transform,
        width: f64,
        _spacing: f64,
        font_size: f64,
        ch: &str,
    ) -> Result<(), OutputError> {
        if self.glyphs.len() >= self.cap {
            return Ok(());
        }
        let scale = (trm.m11 * trm.m22 - trm.m12 * trm.m21).abs().sqrt();
        let size = (font_size * scale).abs().max(0.1);
        let x = trm.m31;
        let y = self.height - trm.m32;
        if !x.is_finite() || !y.is_finite() {
            return Ok(());
        }
        self.glyphs.push(Glyph { x, y, adv: (width * size).abs(), size, ch: ch.to_string() });
        Ok(())
    }
    fn begin_word(&mut self) -> Result<(), OutputError> {
        Ok(())
    }
    fn end_word(&mut self) -> Result<(), OutputError> {
        Ok(())
    }
    fn end_line(&mut self) -> Result<(), OutputError> {
        Ok(())
    }
}

/// A run of text on one baseline.
#[derive(Debug, Clone)]
struct Seg {
    x0: f64,
    x1: f64,
    y: f64,
    size: f64,
    text: String,
}

fn segments(glyphs: &[Glyph]) -> Vec<Seg> {
    let mut out: Vec<Seg> = Vec::new();
    let mut cur: Option<Seg> = None;
    // Consecutive space glyphs: two or more (a layout gap typed as
    // spaces, "Model    Capacity") end the segment like a real gap.
    let mut blanks = 0usize;
    for g in glyphs {
        let blank = g.ch.trim().is_empty();
        let spaced_out = !blank && blanks >= 2;
        blanks = if blank { blanks + 1 } else { 0 };
        if let Some(s) = cur.as_mut() {
            let same_line = (g.y - s.y).abs() < 0.35 * s.size.max(g.size);
            let gap = g.x - s.x1;
            if same_line && !spaced_out && gap > -0.5 * s.size && gap < 1.6 * s.size {
                if gap > 0.12 * s.size && !s.text.ends_with(' ') && !blank {
                    s.text.push(' ');
                }
                if !(blank && s.text.ends_with(' ')) {
                    s.text.push_str(if blank { " " } else { &g.ch });
                }
                s.x1 = s.x1.max(g.x + g.adv);
                s.size = s.size.max(g.size);
                continue;
            }
            if let Some(done) = cur.take() {
                if !done.text.trim().is_empty() {
                    out.push(done);
                }
            }
        }
        if blank {
            continue;
        }
        cur = Some(Seg { x0: g.x, x1: g.x + g.adv, y: g.y, size: g.size, text: g.ch.clone() });
    }
    if let Some(done) = cur {
        if !done.text.trim().is_empty() {
            out.push(done);
        }
    }
    for s in &mut out {
        s.text = s.text.trim().to_string();
    }
    out
}

fn median(mut v: Vec<f64>) -> f64 {
    if v.is_empty() {
        return 10.0;
    }
    v.sort_by(|a, b| a.total_cmp(b));
    v[v.len() / 2]
}

/// A line: segments on one baseline, left to right.
#[derive(Debug, Clone)]
struct Line {
    y: f64,
    size: f64,
    segs: Vec<Seg>,
}

impl Line {
    /// The segments joined with a two-space gap, except that a dash is
    /// glued to the text it belongs inside: content streams draw hyphens
    /// and dashes out of order, which splits "Tip-Off" into three segments
    /// whose boxes overlap or touch. A real gap (a table cell holding a
    /// dash) is kept.
    fn text(&self) -> String {
        let is_dash = |c: char| matches!(c, '-' | '\u{2010}' | '\u{2011}' | '\u{2013}' | '\u{2014}');
        let mut out = String::new();
        for (i, s) in self.segs.iter().enumerate() {
            if let Some(prev) = i.checked_sub(1).map(|j| &self.segs[j]) {
                let glued = (s.text.starts_with(is_dash) || prev.text.ends_with(is_dash))
                    && s.x0 < prev.x1 + 0.3 * s.size.max(prev.size);
                if !glued {
                    out.push_str("  ");
                }
            }
            out.push_str(&s.text);
        }
        out
    }
}

fn lines(mut segs: Vec<Seg>) -> Vec<Line> {
    segs.sort_by(|a, b| a.y.total_cmp(&b.y).then(a.x0.total_cmp(&b.x0)));
    let mut out: Vec<Line> = Vec::new();
    for s in segs {
        if let Some(l) = out.last_mut() {
            if (s.y - l.y).abs() < 0.4 * l.size.max(s.size) {
                l.size = l.size.max(s.size);
                l.segs.push(s);
                continue;
            }
        }
        out.push(Line { y: s.y, size: s.size, segs: vec![s] });
    }
    for l in &mut out {
        l.segs.sort_by(|a, b| a.x0.total_cmp(&b.x0));
    }
    out
}

/// Recursive XY cut. Returns leaf regions in reading order.
fn xy_cut(segs: Vec<Seg>, body: f64, depth: usize, out: &mut Vec<Vec<Seg>>) {
    if segs.len() <= 1 || depth > 24 {
        out.push(segs);
        return;
    }
    // Horizontal bands: y intervals [y - size, y + 0.25 size].
    let mut ys: Vec<(f64, f64)> = segs.iter().map(|s| (s.y - s.size, s.y + 0.25 * s.size)).collect();
    ys.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut cuts = Vec::new();
    let mut end = ys[0].1;
    for &(a, b) in &ys[1..] {
        if a - end > 0.9 * body {
            cuts.push((end + a) / 2.0);
        }
        end = end.max(b);
    }
    if !cuts.is_empty() {
        let mut bands: Vec<Vec<Seg>> = vec![Vec::new(); cuts.len() + 1];
        for s in segs {
            let i = cuts.iter().filter(|&&c| s.y > c).count();
            bands[i].push(s);
        }
        for b in bands.into_iter().filter(|b| !b.is_empty()) {
            xy_cut(b, body, depth + 1, out);
        }
        return;
    }
    // Vertical gutters.
    let mut xs: Vec<(f64, f64)> = segs.iter().map(|s| (s.x0, s.x1)).collect();
    xs.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut end = xs[0].1;
    let mut best: Option<(f64, f64)> = None; // (width, position)
    for &(a, b) in &xs[1..] {
        let w = a - end;
        if w > 1.2 * body && best.is_none_or(|(bw, _)| w > bw) {
            best = Some((w, (end + a) / 2.0));
        }
        end = end.max(b);
    }
    if let Some((_, at)) = best {
        let (left, right): (Vec<Seg>, Vec<Seg>) = segs.iter().cloned().partition(|s| s.x1 <= at);
        let prose = |side: &[Seg]| {
            let n = side.len();
            let chars: usize = side.iter().map(|s| s.text.chars().count()).sum();
            n >= 3 && chars / n.max(1) >= 18
        };
        if prose(&left) && prose(&right) {
            xy_cut(left, body, depth + 1, out);
            xy_cut(right, body, depth + 1, out);
            return;
        }
    }
    out.push(segs);
}

fn normalise(s: &str) -> String {
    let mut out = String::new();
    let mut digit = false;
    for c in s.chars() {
        if c.is_ascii_digit() {
            if !digit {
                out.push('#');
            }
            digit = true;
            continue;
        }
        digit = false;
        if c.is_whitespace() {
            if !out.ends_with(' ') {
                out.push(' ');
            }
        } else {
            out.extend(c.to_lowercase());
        }
    }
    out.trim().to_string()
}

struct Page {
    n: u32,
    width: f64,
    height: f64,
    lines: Vec<Line>,
}

/// Running lines found by [`running_lines`].
#[derive(Default)]
struct Running {
    headers: Vec<String>,
    footers: Vec<String>,
    /// Per page, the removed lines whose text differs from the kept
    /// instance only in digits ("Page 5", "... Rules 106177"): the page's
    /// own wording, kept on that page so a question about it finds it.
    variants: HashMap<u32, (Vec<String>, Vec<String>)>,
}

/// Finds repeated margin lines and removes them from the pages.
fn running_lines(pages: &mut [Page]) -> Running {
    let text_pages = pages.iter().filter(|p| !p.lines.is_empty()).count();
    if text_pages < 2 {
        return Running::default();
    }
    let need = (text_pages as f64 * 0.5).ceil().max(2.0) as usize;
    let key = |p: &Page, l: &Line| -> Option<(bool, String)> {
        let top = l.y < p.height * 0.1;
        let bottom = l.y > p.height * 0.9;
        (top || bottom).then(|| (top, normalise(&l.text())))
    };
    let mut counts: HashMap<(bool, String), usize> = HashMap::new();
    for p in pages.iter() {
        let mut seen = Vec::new();
        for l in &p.lines {
            if let Some(k) = key(p, l) {
                if !seen.contains(&k) {
                    seen.push(k.clone());
                    *counts.entry(k).or_default() += 1;
                }
            }
        }
    }
    let mut headers = Vec::new();
    let mut footers = Vec::new();
    let mut variants: HashMap<u32, (Vec<String>, Vec<String>)> = HashMap::new();
    for p in pages.iter_mut() {
        let (h, w) = (p.height, p.width);
        let _ = w;
        let mut keep = Vec::new();
        for l in std::mem::take(&mut p.lines) {
            let top = l.y < h * 0.1;
            let bottom = l.y > h * 0.9;
            let k = (top, normalise(&l.text()));
            if (top || bottom) && counts.get(&k).copied().unwrap_or(0) >= need {
                let t = l.text();
                let list = if top { &mut headers } else { &mut footers };
                let has_letters = t.chars().any(|c| c.is_alphabetic());
                if has_letters {
                    match list.iter().find(|x: &&(String, String)| x.0 == k.1) {
                        None => list.push((k.1.clone(), t)),
                        Some((_, first)) if *first != t => {
                            let v = variants.entry(p.n).or_default();
                            if top { &mut v.0 } else { &mut v.1 }.push(t);
                        }
                        Some(_) => {}
                    }
                }
                continue;
            }
            keep.push(l);
        }
        p.lines = keep;
    }
    Running {
        headers: headers.into_iter().map(|x| x.1).collect(),
        footers: footers.into_iter().map(|x| x.1).collect(),
        variants,
    }
}

fn join_lines(ls: &[Line]) -> String {
    let mut s = String::new();
    for l in ls {
        let t = l.text();
        if s.ends_with('-')
            && t.chars().next().is_some_and(|c| c.is_lowercase())
            && s.chars().rev().nth(1).is_some_and(char::is_alphabetic)
        {
            s.pop();
        } else if !s.is_empty() {
            s.push(' ');
        }
        s.push_str(&t);
    }
    s
}

/// Two lines that look like rows of one table: the same number (two or
/// more) of gap-separated cells. Positions are not compared: tables typed
/// with spaces in a proportional font do not align.
fn aligned(a: &Line, b: &Line) -> bool {
    a.segs.len() >= 2 && a.segs.len() == b.segs.len()
}

fn emit_region(ls: Vec<Line>, body: f64, out: &mut Out) -> CResult<()> {
    let mut i = 0;
    let mut para: Vec<Line> = Vec::new();
    let flush = |para: &mut Vec<Line>, out: &mut Out| -> CResult<()> {
        if !para.is_empty() {
            out.paragraph(&join_lines(para))?;
            para.clear();
        }
        Ok(())
    };
    while i < ls.len() {
        // A table: three or more aligned multi-segment lines.
        let mut j = i;
        while j + 1 < ls.len() && aligned(&ls[j], &ls[j + 1]) {
            j += 1;
        }
        if j - i + 1 >= 3 {
            flush(&mut para, out)?;
            let rows: Vec<Vec<String>> =
                ls[i..=j].iter().map(|l| l.segs.iter().map(|s| s.text.clone()).collect()).collect();
            out.table(&rows, false, None)?;
            i = j + 1;
            continue;
        }
        let l = &ls[i];
        let t = l.text();
        if l.size > 1.25 * body && t.chars().count() < 120 {
            flush(&mut para, out)?;
            let level = if l.size > 1.8 * body { 1 } else { 2 };
            // Consecutive heading lines of the same size are one heading.
            let mut k = i + 1;
            let mut ht = t;
            while k < ls.len() && (ls[k].size - l.size).abs() < 0.5 && ls[k].y - ls[k - 1].y < 1.6 * l.size {
                ht.push(' ');
                ht.push_str(&ls[k].text());
                k += 1;
            }
            out.heading(level, &ht)?;
            i = k;
            continue;
        }
        if let Some(prev) = para.last() {
            let gap = l.y - prev.y;
            if gap > 1.6 * body.max(prev.size) || gap < 0.0 {
                flush(&mut para, out)?;
            }
        }
        para.push(l.clone());
        i += 1;
    }
    flush(&mut para, out)
}

fn page_has_images(doc: &Document, id: lopdf::ObjectId) -> bool {
    if doc.get_page_images(id).map(|v| !v.is_empty()).unwrap_or(false) {
        return true;
    }
    if let Ok(content) = doc.get_page_content(id) {
        if content.windows(4).any(|w| w == b"\nBI " || w == b" BI\n" || w == b"\nBI\n") {
            return true;
        }
    }
    // Form XObjects may wrap images.
    if let Ok((res, _)) = doc.get_page_resources(id) {
        if let Some(x) = res
            .and_then(|r| r.get(b"XObject").ok())
            .and_then(|o| doc.dereference(o).ok())
            .and_then(|(_, o)| o.as_dict().ok())
        {
            return !x.is_empty();
        }
    }
    false
}

/// A PDF text string: UTF-16BE with a byte order mark, otherwise treated
/// as Latin-1 (PDFDocEncoding agrees with it on everything printable).
fn pdf_string(b: &[u8]) -> String {
    if b.starts_with(&[0xFE, 0xFF]) {
        let units: Vec<u16> = b[2..].as_chunks::<2>().0.iter().map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
        return String::from_utf16_lossy(&units);
    }
    b.iter().map(|&c| c as char).collect()
}

/// How deep a field value (an array of arrays) is followed.
const MAX_VALUE_DEPTH: usize = 8;

/// Longest value kept for one form field, in bytes.
const MAX_VALUE_BYTES: usize = 4096;

/// The state of one form walk: the node budget shared by fields and value elements, and the objects seen.
struct Walk {
    budget: usize,
    visited: usize,
    seen: std::collections::HashSet<lopdf::ObjectId>,
}

/// A field value. Every element visited counts against the walk's one budget, a reference already on the
/// current value path is skipped (so an array holding itself cannot loop), and the result is cut at
/// `MAX_VALUE_BYTES`.
fn field_value(
    doc: &Document,
    w: &mut Walk,
    o: &lopdf::Object,
    depth: usize,
    path: &mut Vec<lopdf::ObjectId>,
) -> String {
    if depth > MAX_VALUE_DEPTH || w.visited >= w.budget {
        return String::new();
    }
    w.visited += 1;
    if let lopdf::Object::Reference(id) = o {
        if path.contains(id) {
            return String::new();
        }
        path.push(*id);
        let v = field_value_of(doc, w, o, depth, path);
        path.pop();
        return v;
    }
    field_value_of(doc, w, o, depth, path)
}

fn field_value_of(
    doc: &Document,
    w: &mut Walk,
    o: &lopdf::Object,
    depth: usize,
    path: &mut Vec<lopdf::ObjectId>,
) -> String {
    let mut v = match doc.dereference(o).map(|x| x.1) {
        Ok(lopdf::Object::String(b, _)) => pdf_string(b),
        Ok(lopdf::Object::Name(n)) => {
            let n = String::from_utf8_lossy(n).into_owned();
            if n == "Off" {
                String::new()
            } else {
                n
            }
        }
        Ok(lopdf::Object::Array(a)) => {
            let mut out = String::new();
            for x in a {
                if out.len() >= MAX_VALUE_BYTES || w.visited >= w.budget {
                    break;
                }
                let e = field_value(doc, w, x, depth + 1, path);
                if !e.is_empty() {
                    if !out.is_empty() {
                        out.push_str(", ");
                    }
                    out.push_str(&e);
                }
            }
            out
        }
        _ => String::new(),
    };
    if v.len() > MAX_VALUE_BYTES {
        let mut cut = MAX_VALUE_BYTES;
        while !v.is_char_boundary(cut) {
            cut -= 1;
        }
        v.truncate(cut);
    }
    v
}

/// Filled AcroForm fields as (label, value): the tooltip when the field
/// has one, otherwise its qualified name. Empty fields are left out.
fn form_fields(doc: &Document) -> Vec<(String, String)> {
    form_fields_budgeted(doc, MAX_FORM_NODES).0
}

/// Most field nodes one form walk visits, whatever the form's shape: a PDF can point many `Kids` at the same
/// child or loop them, so a small graph could otherwise cost exponential work before the depth limit stops it.
const MAX_FORM_NODES: usize = 50_000;

/// [`form_fields`] with an explicit node budget; also returns how many nodes were visited. Each referenced
/// object is visited once (repeats and cycles are skipped); at the budget the walk stops and keeps what it has.
fn form_fields_budgeted(doc: &Document, budget: usize) -> (Vec<(String, String)>, usize) {
    const MAX_FIELDS: usize = 20_000;
    fn walk(
        doc: &Document,
        w: &mut Walk,
        o: &lopdf::Object,
        prefix: &str,
        depth: usize,
        out: &mut Vec<(String, String)>,
    ) {
        if depth > 16 || out.len() >= MAX_FIELDS || w.visited >= w.budget {
            return;
        }
        if let lopdf::Object::Reference(id) = o {
            if !w.seen.insert(*id) {
                return;
            }
        }
        w.visited += 1;
        let Ok(d) = doc.dereference(o).map(|x| x.1).and_then(|x| x.as_dict()) else { return };
        let mut name = prefix.to_string();
        if let Some(t) = d.get(b"T").ok().and_then(|t| t.as_str().ok()) {
            if !name.is_empty() {
                name.push('.');
            }
            name.push_str(&pdf_string(t));
        }
        if let Some(v) =
            d.get(b"V").ok().map(|v| field_value(doc, w, v, 0, &mut Vec::new())).filter(|v| !v.trim().is_empty())
        {
            let label = d
                .get(b"TU")
                .ok()
                .and_then(|t| t.as_str().ok())
                .map(pdf_string)
                .filter(|t| !t.trim().is_empty())
                .unwrap_or_else(|| name.clone());
            out.push((label, v));
        }
        if let Some(kids) = d.get(b"Kids").ok().and_then(|k| doc.dereference(k).ok()).and_then(|k| k.1.as_array().ok())
        {
            for k in kids {
                walk(doc, w, k, &name, depth + 1, out);
            }
        }
    }
    let mut out = Vec::new();
    let mut w = Walk { budget, visited: 0, seen: Default::default() };
    let Some(fields) = doc
        .catalog()
        .ok()
        .and_then(|c| c.get(b"AcroForm").ok())
        .and_then(|a| doc.dereference(a).ok())
        .and_then(|a| a.1.as_dict().ok())
        .and_then(|a| a.get(b"Fields").ok())
        .and_then(|f| doc.dereference(f).ok())
        .and_then(|f| f.1.as_array().ok())
    else {
        return (out, 0);
    };
    for f in fields {
        walk(doc, &mut w, f, "", 0, &mut out);
    }
    (out, w.visited)
}

/// Converts a PDF.
pub fn convert(ctx: &Ctx, out: &mut Out) -> CResult<Conversion> {
    let doc = match catch_unwind(|| Document::load_mem(ctx.bytes)) {
        Ok(Ok(d)) => d,
        Ok(Err(lopdf::Error::InvalidPassword)) => return Err(ConvertError::encrypted("password-protected PDF")),
        Ok(Err(e)) => return Err(ConvertError::malformed(format!("PDF: {e}"))),
        Err(_) => return Err(ConvertError::malformed("PDF parser panicked")),
    };
    if doc.is_encrypted() && !doc.was_encrypted() {
        return Err(ConvertError::encrypted("password-protected PDF (user password required)"));
    }
    let page_ids = doc.get_pages();
    let mut conv = Conversion::default();
    let mut pages: Vec<Page> = Vec::new();
    let mut failed = Vec::new();
    // Glyph budget: a bound on memory per document, well above any real
    // page's text.
    let mut budget = (ctx.opts.max_text_bytes as usize).max(1 << 16);
    for (&n, &id) in &page_ids {
        let mut col = Collector { cap: budget, ..Default::default() };
        let r = catch_unwind(AssertUnwindSafe(|| pdf_extract::output_doc_page(&doc, &mut col, n)));
        let (width, height, glyphs) = match r {
            Ok(Ok(())) => col.pages.remove(&n).unwrap_or((612.0, 792.0, Vec::new())),
            Ok(Err(_)) | Err(_) => {
                failed.push(n);
                (612.0, 792.0, Vec::new())
            }
        };
        budget = budget.saturating_sub(glyphs.len());
        let segs = segments(&glyphs);
        pages.push(Page { n, width, height, lines: lines(segs) });
        if pages.last().is_some_and(|p| p.lines.is_empty()) && page_has_images(&doc, id) {
            conv.pages_without_text.push(n);
        }
    }
    conv.pages = Some(page_ids.len() as u32);
    if !failed.is_empty() {
        conv.warnings.push(format!("text extraction failed on page(s) {failed:?}"));
    }
    let any_text = pages.iter().any(|p| !p.lines.is_empty());
    if !any_text {
        if !failed.is_empty() && failed.len() == page_ids.len() {
            return Err(ConvertError::malformed("text extraction failed on every page"));
        }
        return Err(ConvertError::Skip(
            SkipReason::NoTextLayer,
            if conv.pages_without_text.is_empty() {
                "PDF has no text layer".into()
            } else {
                format!(
                    "PDF pages are images without a text layer ({} of {})",
                    conv.pages_without_text.len(),
                    page_ids.len()
                )
            },
        ));
    }
    if !conv.pages_without_text.is_empty() {
        conv.warnings.push(format!("page(s) {:?} are images without a text layer", conv.pages_without_text));
    }
    let Running { headers, footers, mut variants } = running_lines(&mut pages);
    for h in &headers {
        out.block(ElementKind::Header, h)?;
    }
    for p in pages {
        out.marker(ElementKind::PageBreak, Some(Unit::Page(p.n)), None)?;
        let (page_headers, page_footers) = variants.remove(&p.n).unwrap_or_default();
        for h in &page_headers {
            out.block(ElementKind::Header, h)?;
        }
        let body = median(p.lines.iter().flat_map(|l| l.segs.iter().map(|s| s.size)).collect());
        let segs: Vec<Seg> = p.lines.into_iter().flat_map(|l| l.segs).collect();
        let mut regions = Vec::new();
        xy_cut(segs, body, 0, &mut regions);
        for r in regions {
            emit_region(lines(r), body, out)?;
        }
        for f in &page_footers {
            out.block(ElementKind::Footer, f)?;
        }
    }
    out.set_unit(None);
    let fields = form_fields(&doc);
    if !fields.is_empty() {
        let rows: Vec<Vec<String>> = fields.into_iter().map(|(k, v)| vec![k, v]).collect();
        out.table(&rows, false, Some("Form fields"))?;
    }
    for f in &footers {
        out.block(ElementKind::Footer, f)?;
    }
    Ok(conv)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seg(x0: f64, y: f64, text: &str) -> Seg {
        Seg { x0, x1: x0 + 5.0 * text.len() as f64, y, size: 10.0, text: text.into() }
    }

    /// A document whose catalog's AcroForm lists `fields`.
    fn form_doc(mut doc: Document, fields: Vec<lopdf::Object>) -> Document {
        use lopdf::{dictionary, Object};
        let form = doc.add_object(dictionary! { "Fields" => Object::Array(fields) });
        let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "AcroForm" => form });
        doc.trailer.set("Root", catalog);
        doc
    }

    #[test]
    fn form_walk_skips_repeats_and_cycles_and_stops_at_its_budget() {
        use lopdf::{dictionary, Object};
        // 12 layers of 8 fields, every field listing all 8 of the next layer (8^12 paths), the last layer
        // looping back to the first: without a visited set this never finishes.
        let mut doc = Document::with_version("1.5");
        let ids: Vec<Vec<lopdf::ObjectId>> = (0..12).map(|_| (0..8).map(|_| doc.new_object_id()).collect()).collect();
        for (l, layer) in ids.iter().enumerate() {
            let next = &ids[(l + 1) % ids.len()];
            for (i, id) in layer.iter().enumerate() {
                let kids: Vec<Object> = next.iter().map(|k| Object::Reference(*k)).collect();
                let d = dictionary! { "T" => Object::string_literal(format!("f{l}_{i}")),
                "V" => Object::string_literal("x"), "Kids" => Object::Array(kids) };
                doc.objects.insert(*id, Object::Dictionary(d));
            }
        }
        let doc = form_doc(doc, ids[0].iter().map(|i| Object::Reference(*i)).collect());
        let started = std::time::Instant::now();
        let (fields, visited) = form_fields_budgeted(&doc, MAX_FORM_NODES);
        assert!(started.elapsed().as_secs() < 5);
        assert_eq!(visited, 192, "each field object and its value are visited once");
        assert_eq!(fields.len(), 96);
        // A smaller budget stops the walk early and keeps what was extracted.
        let (fields, visited) = form_fields_budgeted(&doc, 10);
        assert_eq!(visited, 10);
        assert_eq!(fields.len(), 5);
        // A wide, flat form is cut at the budget too.
        let mut doc = Document::with_version("1.5");
        let many: Vec<Object> = (0..500)
            .map(|i| {
                Object::Reference(doc.add_object(
                    dictionary! { "T" => Object::string_literal(format!("g{i}")), "V" => Object::string_literal("y") },
                ))
            })
            .collect();
        let doc = form_doc(doc, many);
        assert_eq!(form_fields_budgeted(&doc, 100).1, 100);
    }

    #[test]
    fn form_value_array_holding_itself_stays_within_the_budget() {
        use lopdf::{dictionary, Object};
        let mut doc = Document::with_version("1.5");
        let arr = doc.new_object_id();
        let elems: Vec<Object> = (0..1000).map(|_| Object::Reference(arr)).collect();
        doc.objects.insert(arr, Object::Array(elems));
        let field = doc.add_object(dictionary! { "T" => Object::string_literal("f"), "V" => Object::Reference(arr) });
        let doc = form_doc(doc, vec![Object::Reference(field)]);
        let started = std::time::Instant::now();
        let (fields, visited) = form_fields_budgeted(&doc, MAX_FORM_NODES);
        assert!(started.elapsed().as_secs() < 5);
        assert!(visited <= MAX_FORM_NODES, "{visited}");
        assert!(fields.is_empty(), "{fields:?}");
        // Many references to one shared array are cut by the shared budget, not walked 1000^8 times.
        let mut doc = Document::with_version("1.5");
        let inner = doc.add_object(Object::Array(vec![Object::string_literal("v")]));
        let outer = doc.add_object(Object::Array((0..1000).map(|_| Object::Reference(inner)).collect()));
        let field = doc.add_object(dictionary! { "T" => Object::string_literal("g"), "V" => Object::Reference(outer) });
        let doc = form_doc(doc, vec![Object::Reference(field)]);
        let (fields, visited) = form_fields_budgeted(&doc, 500);
        assert_eq!(visited, 500);
        assert!(fields[0].1.len() <= MAX_VALUE_BYTES);
    }

    #[test]
    fn form_values_stop_at_the_array_depth_limit() {
        use lopdf::{Object, StringFormat};
        let mut v = Object::String(b"deep".to_vec(), StringFormat::Literal);
        for _ in 0..(MAX_VALUE_DEPTH + 5) {
            v = Object::Array(vec![v]);
        }
        let doc = Document::with_version("1.5");
        assert_eq!(
            field_value(
                &doc,
                &mut Walk { budget: MAX_FORM_NODES, visited: 0, seen: Default::default() },
                &v,
                0,
                &mut Vec::new()
            ),
            ""
        );
        let mut v = Object::String(b"ok".to_vec(), StringFormat::Literal);
        for _ in 0..MAX_VALUE_DEPTH {
            v = Object::Array(vec![v]);
        }
        assert_eq!(
            field_value(
                &doc,
                &mut Walk { budget: MAX_FORM_NODES, visited: 0, seen: Default::default() },
                &v,
                0,
                &mut Vec::new()
            ),
            "ok"
        );
        // Extremely deep nesting does not overflow the stack.
        let mut v = Object::Null;
        for _ in 0..100_000 {
            v = Object::Array(vec![v]);
        }
        assert_eq!(
            field_value(
                &doc,
                &mut Walk { budget: MAX_FORM_NODES, visited: 0, seen: Default::default() },
                &v,
                0,
                &mut Vec::new()
            ),
            ""
        );
        std::mem::forget(v);
    }

    #[test]
    fn two_columns_read_column_by_column() {
        let mut segs = vec![seg(50.0, 40.0, "Title of the two column page")];
        for i in 0..5 {
            let y = 80.0 + 12.0 * i as f64;
            segs.push(seg(50.0, y, &format!("left column line {i} with prose")));
            segs.push(seg(320.0, y, &format!("right column line {i} with prose")));
        }
        let mut regions = Vec::new();
        xy_cut(segs, 10.0, 0, &mut regions);
        let order: Vec<String> = regions.into_iter().flat_map(lines).map(|l| l.text()).collect();
        assert_eq!(order[0], "Title of the two column page");
        assert!(order[1].starts_with("left column line 0"));
        assert!(order[5].starts_with("left column line 4"));
        assert!(order[6].starts_with("right column line 0"));
    }

    #[test]
    fn tables_stay_row_wise() {
        let mut segs = Vec::new();
        for (i, (a, b)) in [("Model", "Capacity"), ("X-10", "120 kg/h"), ("Y-20", "300 kg/h")].iter().enumerate() {
            let y = 100.0 + 12.0 * i as f64;
            segs.push(seg(50.0, y, a));
            segs.push(seg(300.0, y, b));
        }
        let mut regions = Vec::new();
        xy_cut(segs, 10.0, 0, &mut regions);
        assert_eq!(regions.len(), 1);
        let ls = lines(regions.remove(0));
        assert_eq!(ls[1].text(), "X-10  120 kg/h");
    }

    #[test]
    fn dashes_are_glued_to_their_words_unless_a_real_gap_separates_them() {
        // "Tip-Off" drawn as three runs whose boxes touch or overlap.
        let l = Line {
            y: 10.0,
            size: 10.0,
            segs: vec![seg(0.0, 10.0, "Tip"), seg(14.0, 10.0, "-"), seg(16.0, 10.0, "Off")],
        };
        assert_eq!(l.text(), "Tip-Off");
        let l = Line { y: 10.0, size: 10.0, segs: vec![seg(0.0, 10.0, "TRL 4"), seg(24.0, 10.0, "-5")] };
        assert_eq!(l.text(), "TRL 4-5");
        // A table cell holding only a dash, far from its neighbours, stays a cell.
        let l = Line { y: 10.0, size: 10.0, segs: vec![seg(0.0, 10.0, "Total"), seg(200.0, 10.0, "\u{2013}")] };
        assert_eq!(l.text(), "Total  \u{2013}");
    }

    #[test]
    fn pdf_strings_decode_utf16_and_latin1() {
        assert_eq!(pdf_string(&[0xFE, 0xFF, 0x00, 0x41, 0x00, 0xE9]), "A\u{e9}");
        assert_eq!(pdf_string(b"Name \xe9"), "Name \u{e9}");
    }

    #[test]
    fn running_lines_keep_each_pages_own_wording() {
        let mk = |n: u32, header: &str, footer: &str| Page {
            n,
            width: 600.0,
            height: 800.0,
            lines: vec![
                Line { y: 30.0, size: 9.0, segs: vec![seg(50.0, 30.0, header)] },
                Line { y: 400.0, size: 10.0, segs: vec![seg(50.0, 400.0, &format!("body text of page {n}"))] },
                Line { y: 770.0, size: 9.0, segs: vec![seg(50.0, 770.0, footer)] },
            ],
        };
        let mut pages =
            vec![mk(1, "Rules 106177", "Page 5"), mk(2, "Rules 106178", "Page 6"), mk(3, "Rules 106179", "Page 7")];
        let r = running_lines(&mut pages);
        assert_eq!(r.headers, vec!["Rules 106177".to_string()]);
        assert_eq!(r.footers, vec!["Page 5".to_string()]);
        assert_eq!(r.variants[&2].0, vec!["Rules 106178".to_string()]);
        assert_eq!(r.variants[&3].1, vec!["Page 7".to_string()]);
        assert!(!r.variants.contains_key(&1));
        assert!(pages.iter().all(|p| p.lines.len() == 1));
    }

    #[test]
    fn digits_are_ignored_for_running_lines() {
        assert_eq!(normalise("Catalogue edition CE-123 - page 1"), normalise("Catalogue edition CE-123 - page 2"));
    }
}
