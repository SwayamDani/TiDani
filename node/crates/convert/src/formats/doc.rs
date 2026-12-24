//! Legacy Word 97-2003 (`.doc`, [MS-DOC]) text through the piece table.
//!
//! The FIB gives the text's character counts per sub-document (main text,
//! footnotes, headers, annotations, endnotes, text boxes) and the location
//! of the CLX in the table stream; the CLX's piece table maps character
//! positions to 8-bit (cp1252) or UTF-16 runs of the WordDocument stream.
//! Headers and footers are told apart with the PlcfHdd story table.
//! Special characters: paragraph marks split paragraphs, cell marks build
//! table rows (a doubled mark ends a row), field codes are dropped and their
//! results kept, object anchors dropped, tracked deletions (the
//! `sprmCFRMarkDel` character property) dropped.
//!
//! Not read: styles (so no headings), lists as lists, character
//! formatting. Word 6/95 files (nFib below 193) and encrypted or
//! obfuscated files are skipped with a typed reason.

use std::io::{Cursor, Read};

use crate::convert::Ctx;
use crate::document::ElementKind;
use crate::emit::{CResult, ConvertError, Out};
use crate::outcome::{Conversion, SkipReason};

fn u16_at(b: &[u8], o: usize) -> Option<u16> {
    b.get(o..o + 2).map(|x| u16::from_le_bytes([x[0], x[1]]))
}
fn u32_at(b: &[u8], o: usize) -> Option<u32> {
    b.get(o..o + 4).map(|x| u32::from_le_bytes([x[0], x[1], x[2], x[3]]))
}

fn read_stream(c: &mut cfb::CompoundFile<Cursor<&[u8]>>, name: &str, max: u64) -> CResult<Vec<u8>> {
    let mut s = c.open_stream(name).map_err(|e| ConvertError::malformed(format!("missing stream {name}: {e}")))?;
    let mut b = Vec::new();
    s.by_ref().take(max + 1).read_to_end(&mut b)?;
    if b.len() as u64 > max {
        return Err(ConvertError::too_large(format!("stream {name} over {max} bytes")));
    }
    Ok(b)
}

/// A piece: character positions `[cp_start, cp_end)` stored at byte `fc`.
struct Piece {
    cp_start: u32,
    cp_end: u32,
    fc: u32,
    compressed: bool,
}

fn pieces(table: &[u8], fc_clx: usize, lcb_clx: usize) -> CResult<Vec<Piece>> {
    let clx = table
        .get(fc_clx..fc_clx.saturating_add(lcb_clx))
        .ok_or_else(|| ConvertError::malformed("CLX outside the table stream"))?;
    let mut i = 0;
    while i < clx.len() && clx[i] == 0x01 {
        let cb = u16_at(clx, i + 1).ok_or_else(|| ConvertError::malformed("truncated Prc"))? as usize;
        i += 3 + cb;
    }
    if clx.get(i) != Some(&0x02) {
        return Err(ConvertError::malformed("no piece table in CLX"));
    }
    let lcb = u32_at(clx, i + 1).ok_or_else(|| ConvertError::malformed("truncated Pcdt"))? as usize;
    let plc = clx.get(i + 5..i + 5 + lcb).ok_or_else(|| ConvertError::malformed("truncated PlcPcd"))?;
    if plc.len() < 4 || (plc.len() - 4) % 12 != 0 {
        return Err(ConvertError::malformed("bad PlcPcd size"));
    }
    let n = (plc.len() - 4) / 12;
    let mut out = Vec::with_capacity(n);
    for k in 0..n {
        let cp_start = u32_at(plc, 4 * k).unwrap_or(0);
        let cp_end = u32_at(plc, 4 * (k + 1)).unwrap_or(0);
        let pcd = 4 * (n + 1) + 8 * k;
        let raw = u32_at(plc, pcd + 2).unwrap_or(0);
        out.push(Piece { cp_start, cp_end, fc: raw & 0x3FFF_FFFF, compressed: raw & 0x4000_0000 != 0 });
    }
    Ok(out)
}

/// Byte ranges of the WordDocument stream marked as tracked deletions
/// (`sprmCFRMarkDel` in the character property FKPs), sorted.
fn deleted_ranges(word: &[u8], table: &[u8], fc_bte: usize, lcb_bte: usize) -> Vec<(u32, u32)> {
    let mut out = Vec::new();
    let Some(plc) = table.get(fc_bte..fc_bte.saturating_add(lcb_bte)) else { return out };
    if plc.len() < 12 {
        return out;
    }
    let n = (plc.len() - 4) / 8;
    for k in 0..n {
        let pn = (u32_at(plc, 4 * (n + 1) + 4 * k).unwrap_or(0) & 0x3F_FFFF) as usize;
        let Some(page) = word.get(pn * 512..pn * 512 + 512) else { continue };
        let crun = page[511] as usize;
        for i in 0..crun {
            let (Some(fc0), Some(fc1)) = (u32_at(page, 4 * i), u32_at(page, 4 * (i + 1))) else { break };
            let off = page.get(4 * (crun + 1) + i).copied().unwrap_or(0) as usize * 2;
            if off == 0 || off >= 511 {
                continue;
            }
            let cb = page[off] as usize;
            let Some(grpprl) = page.get(off + 1..off + 1 + cb) else { continue };
            let mut j = 0;
            while j + 2 <= grpprl.len() {
                let sprm = u16::from_le_bytes([grpprl[j], grpprl[j + 1]]);
                j += 2;
                let size = match sprm >> 13 {
                    0 | 1 => 1,
                    2 | 4 | 5 => 2,
                    3 => 4,
                    7 => 3,
                    _ => 1 + grpprl.get(j).copied().unwrap_or(0) as usize,
                };
                if sprm == 0x0800 && grpprl.get(j).is_some_and(|&v| v != 0) {
                    out.push((fc0, fc1));
                }
                j += size;
            }
        }
    }
    out.sort_unstable();
    out
}

fn is_deleted(del: &[(u32, u32)], fc: u32) -> bool {
    let i = del.partition_point(|&(a, _)| a <= fc);
    i > 0 && fc < del[i - 1].1
}

/// Text of character positions `[from, to)`, without tracked deletions.
fn text_range(word: &[u8], pieces: &[Piece], del: &[(u32, u32)], from: u32, to: u32) -> String {
    let mut s = String::new();
    for p in pieces {
        let a = from.max(p.cp_start);
        let b = to.min(p.cp_end);
        if a >= b {
            continue;
        }
        let off = (a - p.cp_start) as usize;
        let len = (b - a) as usize;
        if p.compressed {
            let start = p.fc as usize / 2 + off;
            if let Some(bytes) = word.get(start..start + len) {
                let kept: Vec<u8> = bytes
                    .iter()
                    .enumerate()
                    .filter(|(k, _)| !is_deleted(del, (start + k) as u32))
                    .map(|(_, &b)| b)
                    .collect();
                s.push_str(&encoding_rs::WINDOWS_1252.decode_without_bom_handling(&kept).0);
            }
        } else {
            let start = p.fc as usize + 2 * off;
            if let Some(bytes) = word.get(start..start + 2 * len) {
                let units: Vec<u16> = bytes
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .enumerate()
                    .filter(|(k, _)| !is_deleted(del, (start + 2 * k) as u32))
                    .map(|(_, x)| u16::from_le_bytes([x[0], x[1]]))
                    .collect();
                s.push_str(&String::from_utf16_lossy(&units));
            }
        }
    }
    s
}

enum Block {
    Para(String),
    Table(Vec<Vec<String>>),
}

/// Splits sub-document text into paragraphs and tables, dropping field
/// codes and special characters.
fn blocks(raw: &str) -> Vec<Block> {
    let mut out = Vec::new();
    let mut para = String::new();
    let mut cells: Vec<String> = Vec::new();
    let mut rows: Vec<Vec<String>> = Vec::new();
    // Field state: for each open field, whether we are in its result.
    let mut fields: Vec<bool> = Vec::new();
    let mut last_cell = false;
    let in_code = |f: &Vec<bool>| f.iter().any(|r| !r);
    for ch in raw.chars() {
        let cell_mark = ch == '\u{7}';
        match ch {
            '\u{13}' => fields.push(false),
            '\u{14}' => {
                if let Some(r) = fields.last_mut() {
                    *r = true;
                }
            }
            '\u{15}' => {
                fields.pop();
            }
            _ if in_code(&fields) => {}
            '\r' | '\u{C}' => {
                if !cells.is_empty() && !para.trim().is_empty() {
                    // A paragraph inside a cell before its cell mark.
                    para.push(' ');
                    continue;
                }
                if !rows.is_empty() && cells.is_empty() {
                    out.push(Block::Table(std::mem::take(&mut rows)));
                }
                out.push(Block::Para(std::mem::take(&mut para)));
            }
            '\u{7}' => {
                if last_cell {
                    // Row end mark.
                    rows.push(std::mem::take(&mut cells));
                } else {
                    cells.push(std::mem::take(&mut para));
                }
            }
            '\u{B}' => para.push('\n'),
            '\u{1E}' => para.push('-'),
            '\u{9}' => para.push('\t'),
            c if (c as u32) < 0x20 || c == '\u{1F}' => {}
            c => para.push(c),
        }
        last_cell = cell_mark && !last_cell;
    }
    if !cells.is_empty() {
        rows.push(cells);
    }
    if !rows.is_empty() {
        out.push(Block::Table(rows));
    }
    out.push(Block::Para(para));
    out
}

fn emit_blocks(bs: Vec<Block>, out: &mut Out) -> CResult<()> {
    for b in bs {
        match b {
            Block::Para(p) => out.paragraph(&p)?,
            Block::Table(r) => out.table(&r, false, None)?,
        }
    }
    Ok(())
}

fn joined(bs: Vec<Block>) -> String {
    bs.into_iter()
        .map(|b| match b {
            Block::Para(p) => p,
            Block::Table(r) => r.iter().map(|x| x.join(" | ")).collect::<Vec<_>>().join("\n"),
        })
        .filter(|s| !s.trim().is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

/// Converts a .doc.
pub fn convert(ctx: &Ctx, out: &mut Out) -> CResult<Conversion> {
    let mut c = cfb::CompoundFile::open(Cursor::new(ctx.bytes))
        .map_err(|e| ConvertError::malformed(format!("OLE container: {e}")))?;
    let max = ctx.opts.max_member_bytes;
    let word = read_stream(&mut c, "/WordDocument", max)?;
    if u16_at(&word, 0) != Some(0xA5EC) {
        return Err(ConvertError::malformed("WordDocument stream without a FIB"));
    }
    let nfib = u16_at(&word, 2).unwrap_or(0);
    let flags = u16_at(&word, 0x0A).unwrap_or(0);
    if flags & 0x0100 != 0 || flags & 0x8000 != 0 {
        return Err(ConvertError::encrypted("password-protected Word 97-2003 document"));
    }
    if nfib < 0x00C1 {
        return Err(ConvertError::Skip(
            SkipReason::Unsupported,
            format!("Word 6/95 document (nFib {nfib}) not supported"),
        ));
    }
    let table_name = if flags & 0x0200 != 0 { "/1Table" } else { "/0Table" };
    let table = read_stream(&mut c, table_name, max)?;
    // FibBase (32) | csw | fibRgW | cslw | fibRgLw | cbRgFcLcb | fibRgFcLcb
    let csw = u16_at(&word, 32).ok_or_else(|| ConvertError::malformed("truncated FIB"))? as usize;
    let lw = 34 + 2 * csw;
    let cslw = u16_at(&word, lw).ok_or_else(|| ConvertError::malformed("truncated FIB"))? as usize;
    let rglw = lw + 2;
    let ccp = |i: usize| u32_at(&word, rglw + 4 * i).unwrap_or(0);
    let (text, ftn, hdd, atn, edn, txbx, hdr_txbx) = (ccp(3), ccp(4), ccp(5), ccp(7), ccp(8), ccp(9), ccp(10));
    let fclcb = rglw + 4 * cslw + 2;
    let pair = |i: usize| {
        (u32_at(&word, fclcb + 8 * i).unwrap_or(0) as usize, u32_at(&word, fclcb + 8 * i + 4).unwrap_or(0) as usize)
    };
    let (fc_clx, lcb_clx) = pair(33);
    let (fc_hdd, lcb_hdd) = pair(11);
    let ps = pieces(&table, fc_clx, lcb_clx)?;
    let (fc_bte, lcb_bte) = pair(12);
    let del = deleted_ranges(&word, &table, fc_bte, lcb_bte);

    let mut conv = Conversion::default();
    let mut cp = 0u32;
    let main = text_range(&word, &ps, &del, cp, text);
    cp = cp.saturating_add(text);
    let foot = text_range(&word, &ps, &del, cp, cp.saturating_add(ftn));
    cp = cp.saturating_add(ftn);
    let hdd_start = cp;
    cp = cp.saturating_add(hdd);
    let comments = text_range(&word, &ps, &del, cp, cp.saturating_add(atn));
    cp = cp.saturating_add(atn);
    let end = text_range(&word, &ps, &del, cp, cp.saturating_add(edn));
    cp = cp.saturating_add(edn);
    let boxes = text_range(&word, &ps, &del, cp, cp.saturating_add(txbx).saturating_add(hdr_txbx));

    // Header stories: the first six are separators; then per section six
    // stories: even header, odd header, even footer, odd footer, first
    // header, first footer.
    let mut headers: Vec<String> = Vec::new();
    let mut footers: Vec<String> = Vec::new();
    if hdd > 0 && lcb_hdd >= 8 {
        if let Some(plc) = table.get(fc_hdd..fc_hdd + lcb_hdd) {
            let cps: Vec<u32> =
                plc.as_chunks::<4>().0.iter().map(|x| u32::from_le_bytes([x[0], x[1], x[2], x[3]])).collect();
            for i in 6..cps.len().saturating_sub(1) {
                let t = joined(blocks(&text_range(&word, &ps, &del, hdd_start + cps[i], hdd_start + cps[i + 1])));
                if t.trim().is_empty() {
                    continue;
                }
                let list = if matches!((i - 6) % 6, 2 | 3 | 5) { &mut footers } else { &mut headers };
                if !list.contains(&t) {
                    list.push(t);
                }
            }
        }
    }
    for h in &headers {
        out.block(ElementKind::Header, h)?;
    }
    emit_blocks(blocks(&main), out)?;
    emit_blocks(blocks(&boxes), out)?;
    for (raw, kind) in [(foot, ElementKind::Footnote), (end, ElementKind::Footnote), (comments, ElementKind::Comment)] {
        // Notes and comments each end with a paragraph mark.
        for b in blocks(&raw) {
            if let Block::Para(p) = b {
                out.block(kind.clone(), &p)?;
            }
        }
    }
    for f in &footers {
        out.block(ElementKind::Footer, f)?;
    }
    if main.trim().is_empty() {
        conv.warnings.push("document has no main text".into());
    }
    Ok(conv)
}
