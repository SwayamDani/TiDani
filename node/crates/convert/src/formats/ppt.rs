//! Legacy PowerPoint 97-2003 (`.ppt`, [MS-PPT]) by walking records.
//!
//! Slides come in the order of the slide list (`SlideListWithText`,
//! instance 0). A slide's text is the text atoms in its list entry
//! (placeholders, with the title type made a heading) plus the text atoms
//! inside its `SlideContainer` (text boxes), found through the persist
//! directory of the newest user edit. Speaker notes are the text atoms of
//! each `NotesContainer`, matched to slides by `NotesAtom.slideIdRef`.
//!
//! Not read: table structure (cells come out as text boxes), charts and
//! embedded objects. Encrypted files are skipped.

use std::collections::HashMap;
use std::io::{Cursor, Read};

use crate::convert::Ctx;
use crate::document::{ElementKind, Unit};
use crate::emit::{CResult, ConvertError, Out};
use crate::outcome::Conversion;

const MAX_DEPTH: usize = 48;

const SLIDE_LIST: u16 = 0x0FF0;
const SLIDE_PERSIST: u16 = 0x03F3;
const TEXT_HEADER: u16 = 0x0F9F;
const TEXT_CHARS: u16 = 0x0FA0;
const TEXT_BYTES: u16 = 0x0FA8;
const NOTES_ATOM: u16 = 0x03F1;
const USER_EDIT: u16 = 0x0FF5;
const PERSIST_DIR: u16 = 0x1772;
const CRYPT_SESSION: u16 = 0x2F14;

#[derive(Debug, Clone, Copy)]
struct Rec {
    ver: u16,
    instance: u16,
    ty: u16,
    start: usize,
    end: usize,
}

fn rec_at(b: &[u8], o: usize) -> Option<Rec> {
    let h = b.get(o..o + 8)?;
    let vi = u16::from_le_bytes([h[0], h[1]]);
    let ty = u16::from_le_bytes([h[2], h[3]]);
    let len = u32::from_le_bytes([h[4], h[5], h[6], h[7]]) as usize;
    let start = o + 8;
    let end = start.checked_add(len)?.min(b.len());
    Some(Rec { ver: vi & 0xF, instance: vi >> 4, ty, start, end })
}

fn children(b: &[u8], r: Rec) -> Vec<Rec> {
    let mut v = Vec::new();
    let mut o = r.start;
    while o + 8 <= r.end {
        let Some(c) = rec_at(b, o) else { break };
        v.push(c);
        if c.end <= o {
            break;
        }
        o = c.end;
    }
    v
}

fn u32_at(b: &[u8], o: usize) -> Option<u32> {
    b.get(o..o + 4).map(|x| u32::from_le_bytes([x[0], x[1], x[2], x[3]]))
}

fn atom_text(b: &[u8], r: Rec) -> String {
    let data = &b[r.start..r.end];
    let s = if r.ty == TEXT_CHARS {
        let units: Vec<u16> = data.as_chunks::<2>().0.iter().map(|x| u16::from_le_bytes([x[0], x[1]])).collect();
        String::from_utf16_lossy(&units)
    } else {
        // TextBytesAtom: the low bytes of UTF-16 code units.
        data.iter().map(|&c| c as char).collect()
    };
    s.replace(['\r', '\u{B}'], "\n")
}

/// (text type, text) pairs of all text atoms below `r`.
fn texts(b: &[u8], r: Rec, depth: usize, out: &mut Vec<(u32, String)>) {
    if depth > MAX_DEPTH {
        return;
    }
    let mut ty = 4u32;
    for c in children(b, r) {
        match c.ty {
            TEXT_HEADER => ty = u32_at(b, c.start).unwrap_or(4),
            TEXT_CHARS | TEXT_BYTES => out.push((ty, atom_text(b, c))),
            _ if c.ver == 0xF => texts(b, c, depth + 1, out),
            _ => {}
        }
    }
}

/// persistId → stream offset, newest edit first.
fn persist_dir(doc: &[u8], current_user: &[u8]) -> HashMap<u32, usize> {
    let mut map = HashMap::new();
    let Some(mut edit) = u32_at(current_user, 16).map(|o| o as usize) else { return map };
    for _ in 0..64 {
        let Some(r) = rec_at(doc, edit) else { break };
        if r.ty != USER_EDIT {
            break;
        }
        let last = u32_at(doc, r.start + 8).unwrap_or(0) as usize;
        let dir = u32_at(doc, r.start + 12).unwrap_or(0) as usize;
        if let Some(d) = rec_at(doc, dir).filter(|d| d.ty == PERSIST_DIR) {
            let mut o = d.start;
            while o + 4 <= d.end {
                let h = u32_at(doc, o).unwrap_or(0);
                let (first, count) = (h & 0xF_FFFF, (h >> 20) as usize);
                o += 4;
                for k in 0..count {
                    if let Some(off) = u32_at(doc, o + 4 * k) {
                        map.entry(first + k as u32).or_insert(off as usize);
                    }
                }
                o += 4 * count;
            }
        }
        if last == 0 || last == edit {
            break;
        }
        edit = last;
    }
    map
}

fn read(c: &mut cfb::CompoundFile<Cursor<&[u8]>>, name: &str, max: u64) -> Option<Vec<u8>> {
    let mut s = c.open_stream(name).ok()?;
    let mut b = Vec::new();
    s.by_ref().take(max).read_to_end(&mut b).ok()?;
    Some(b)
}

struct SlideEntry {
    slide_id: u32,
    persist: u32,
    texts: Vec<(u32, String)>,
}

/// Converts a .ppt.
pub fn convert(ctx: &Ctx, out: &mut Out) -> CResult<Conversion> {
    let mut c = cfb::CompoundFile::open(Cursor::new(ctx.bytes))
        .map_err(|e| ConvertError::malformed(format!("OLE container: {e}")))?;
    if c.exists("/EncryptedSummary") {
        return Err(ConvertError::encrypted("password-protected PowerPoint 97-2003 file"));
    }
    let max = ctx.opts.max_member_bytes;
    let doc = read(&mut c, "/PowerPoint Document", max)
        .ok_or_else(|| ConvertError::malformed("no PowerPoint Document stream"))?;
    let user = read(&mut c, "/Current User", 4096).unwrap_or_default();
    let dir = persist_dir(&doc, &user);

    // Top-level records: the document container holds the slide lists.
    let mut top = Vec::new();
    let mut o = 0;
    while o + 8 <= doc.len() {
        let Some(r) = rec_at(&doc, o) else { break };
        if r.ty == CRYPT_SESSION {
            return Err(ConvertError::encrypted("encrypted PowerPoint 97-2003 file"));
        }
        top.push(r);
        if r.end <= o {
            break;
        }
        o = r.end;
    }
    let mut slides: Vec<SlideEntry> = Vec::new();
    let mut notes_persist: Vec<u32> = Vec::new();
    for t in top.iter().filter(|r| r.ty == 0x03E8) {
        for list in children(&doc, *t).into_iter().filter(|r| r.ty == SLIDE_LIST) {
            let mut cur: Option<SlideEntry> = None;
            let mut ty = 4u32;
            for a in children(&doc, list) {
                match a.ty {
                    SLIDE_PERSIST => {
                        if list.instance == 0 {
                            if let Some(s) = cur.take() {
                                slides.push(s);
                            }
                            cur = Some(SlideEntry {
                                persist: u32_at(&doc, a.start).unwrap_or(0),
                                slide_id: u32_at(&doc, a.start + 12).unwrap_or(0),
                                texts: Vec::new(),
                            });
                        } else if list.instance == 2 {
                            notes_persist.push(u32_at(&doc, a.start).unwrap_or(0));
                        }
                    }
                    TEXT_HEADER => ty = u32_at(&doc, a.start).unwrap_or(4),
                    TEXT_CHARS | TEXT_BYTES if list.instance == 0 => {
                        if let Some(s) = cur.as_mut() {
                            s.texts.push((ty, atom_text(&doc, a)));
                        }
                    }
                    _ => {}
                }
            }
            if let Some(s) = cur.take() {
                slides.push(s);
            }
        }
    }
    // Notes by the slide they belong to.
    let mut notes: HashMap<u32, String> = HashMap::new();
    for p in notes_persist {
        let Some(r) = dir.get(&p).and_then(|&off| rec_at(&doc, off)) else { continue };
        let slide_ref = children(&doc, r).into_iter().find(|c| c.ty == NOTES_ATOM).and_then(|a| u32_at(&doc, a.start));
        let mut t = Vec::new();
        texts(&doc, r, 0, &mut t);
        let body: Vec<String> = t
            .into_iter()
            .filter(|(ty, _)| *ty == 2 || *ty == 4 || *ty == 1)
            .map(|(_, s)| s.lines().filter(|l| l.trim() != "*").collect::<Vec<_>>().join("\n"))
            .collect();
        if let Some(id) = slide_ref {
            notes.insert(id, body.join("\n"));
        }
    }
    let mut conv = Conversion::default();
    for (i, s) in slides.iter().enumerate() {
        let n = i as u32 + 1;
        out.marker(ElementKind::Slide, Some(Unit::Slide(n)), None)?;
        let mut all = s.texts.clone();
        if let Some(r) = dir.get(&s.persist).and_then(|&off| rec_at(&doc, off)) {
            texts(&doc, r, 0, &mut all);
        }
        for (ty, t) in all {
            if matches!(ty, 0 | 6) {
                out.heading(1, &t)?;
            } else {
                out.paragraph(&t)?;
            }
        }
        if let Some(t) = notes.get(&s.slide_id) {
            out.block(ElementKind::SpeakerNotes, t)?;
        }
    }
    out.set_unit(None);
    conv.slides = Some(slides.len() as u32);
    if slides.is_empty() {
        conv.warnings.push("no slides found in the slide list".into());
    }
    Ok(conv)
}
