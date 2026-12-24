//! RTF: an own tokenizer and group state machine (no crate does this
//! soundly and small enough). Text in `\ansicpg` code pages (`\'hh`
//! escapes) and `\uN` escapes with `\ucN` skipping; paragraphs, line
//! breaks and tabs; tables from `\cell` / `\row`; headers, footers,
//! footnotes and annotations split out; font tables, style sheets,
//! pictures, objects, field instructions, bookmarks and every `\*`
//! destination not known here dropped. Per-font `\fcharset` is not applied
//! (text in a second script under a different font may be mis-decoded).

use encoding_rs::Encoding;

use crate::convert::Ctx;
use crate::document::ElementKind;
use crate::emit::{CResult, ConvertError, Out};
use crate::outcome::Conversion;

const MAX_GROUPS: usize = 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Dest {
    Body,
    Skip,
    Header,
    Footer,
    Footnote,
    Comment,
}

#[derive(Debug, Clone, Copy)]
struct State {
    dest: Dest,
    uc: usize,
    in_table: bool,
    /// Inside a tracked deletion (`\deleted`): text dropped.
    deleted: bool,
}

impl State {
    fn eff(&self) -> Dest {
        if self.deleted {
            Dest::Skip
        } else {
            self.dest
        }
    }
}

enum Block {
    Para(String),
    Table(Vec<Vec<String>>),
}

#[derive(Default)]
struct Sink {
    body: Vec<Block>,
    para: String,
    cells: Vec<String>,
    rows: Vec<Vec<String>>,
    side: Vec<(Dest, String)>,
    side_text: String,
}

impl Sink {
    fn flush_table(&mut self) {
        if !self.cells.is_empty() {
            let c = std::mem::take(&mut self.cells);
            self.rows.push(c);
        }
        if !self.rows.is_empty() {
            self.body.push(Block::Table(std::mem::take(&mut self.rows)));
        }
    }
}

fn codepage(n: i32) -> &'static Encoding {
    let label = match n {
        932 => "shift_jis",
        936 => "gbk",
        949 => "euc-kr",
        950 => "big5",
        874 => "windows-874",
        10000 => "macintosh",
        1250..=1258 => {
            return Encoding::for_label(format!("windows-{n}").as_bytes()).unwrap_or(encoding_rs::WINDOWS_1252)
        }
        65001 => "utf-8",
        _ => "windows-1252",
    };
    Encoding::for_label(label.as_bytes()).unwrap_or(encoding_rs::WINDOWS_1252)
}

fn skip_destination(word: &str) -> bool {
    matches!(
        word,
        "fonttbl"
            | "colortbl"
            | "stylesheet"
            | "info"
            | "pict"
            | "object"
            | "objdata"
            | "themedata"
            | "colorschememapping"
            | "datastore"
            | "latentstyles"
            | "listtable"
            | "listoverridetable"
            | "rsidtbl"
            | "generator"
            | "xmlnstbl"
            | "filetbl"
            | "revtbl"
            | "pgdsctbl"
            | "mmathPr"
            | "bkmkstart"
            | "bkmkend"
            | "fldinst"
            | "nonshppict"
            | "shpinst"
            | "template"
            | "docvar"
            | "xe"
            | "tc"
            | "atnid"
            | "atnauthor"
            | "atntime"
            | "atnref"
            | "atndate"
            | "atnicn"
            | "userprops"
            | "wgrffmtfilter"
            | "listtext"
            | "pntext"
            | "pntxta"
            | "pntxtb"
            | "falt"
            | "panose"
            | "fname"
            | "passwordhash"
            | "protusertbl"
            | "factoidname"
            | "keywords"
    )
}

/// The parsed parts of an RTF file.
struct Parsed {
    sink: Sink,
}

fn parse(bytes: &[u8]) -> CResult<Parsed> {
    let mut enc: &'static Encoding = encoding_rs::WINDOWS_1252;
    let mut stack: Vec<State> = Vec::new();
    let mut st = State { dest: Dest::Body, uc: 1, in_table: false, deleted: false };
    let mut sink = Sink::default();
    let mut pending: Vec<u8> = Vec::new();
    let mut skip_chars = 0usize;
    let mut ignorable_next = false;
    let mut group_start = false;
    let mut i = 0;

    // Appends decoded text to the current destination.
    fn push(sink: &mut Sink, dest: Dest, s: &str) {
        match dest {
            Dest::Body => sink.para.push_str(s),
            Dest::Skip => {}
            _ => sink.side_text.push_str(s),
        }
    }
    let flush = |pending: &mut Vec<u8>, sink: &mut Sink, st: &State, enc: &'static Encoding| {
        if !pending.is_empty() {
            let (t, _, _) = enc.decode(pending);
            push(sink, st.eff(), &t);
            pending.clear();
        }
    };

    while i < bytes.len() {
        let b = bytes[i];
        match b {
            b'{' => {
                flush(&mut pending, &mut sink, &st, enc);
                if stack.len() >= MAX_GROUPS {
                    return Err(ConvertError::malformed("RTF groups nested too deep"));
                }
                stack.push(st);
                group_start = true;
                i += 1;
                continue;
            }
            b'}' => {
                flush(&mut pending, &mut sink, &st, enc);
                let inner = st.dest;
                st = stack.pop().unwrap_or(State { dest: Dest::Body, uc: 1, in_table: false, deleted: false });
                if inner != st.dest && matches!(inner, Dest::Header | Dest::Footer | Dest::Footnote | Dest::Comment) {
                    let t = std::mem::take(&mut sink.side_text);
                    sink.side.push((inner, t));
                }
                ignorable_next = false;
                group_start = false;
                i += 1;
                continue;
            }
            b'\\' => {
                i += 1;
                let Some(&c) = bytes.get(i) else { break };
                if c.is_ascii_alphabetic() {
                    let ws = i;
                    while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
                        i += 1;
                    }
                    let word = std::str::from_utf8(&bytes[ws..i]).unwrap_or("");
                    let ns = i;
                    if i < bytes.len() && bytes[i] == b'-' {
                        i += 1;
                    }
                    let digits = i;
                    while i < bytes.len() && bytes[i].is_ascii_digit() && i - digits < 10 {
                        i += 1;
                    }
                    let param: Option<i32> = std::str::from_utf8(&bytes[ns..i]).ok().and_then(|p| p.parse().ok());
                    if i < bytes.len() && bytes[i] == b' ' {
                        i += 1;
                    }
                    let at_start = std::mem::take(&mut group_start);
                    let ignorable = std::mem::take(&mut ignorable_next);
                    if word == "bin" {
                        flush(&mut pending, &mut sink, &st, enc);
                        i += param.unwrap_or(0).max(0) as usize;
                        continue;
                    }
                    if word == "u" {
                        flush(&mut pending, &mut sink, &st, enc);
                        let v = param.unwrap_or(0);
                        let v = if v < 0 { v + 65536 } else { v } as u32;
                        if let Some(ch) = char::from_u32(v) {
                            push(&mut sink, st.eff(), ch.encode_utf8(&mut [0; 4]));
                        }
                        skip_chars = st.uc;
                        continue;
                    }
                    if skip_chars > 0 {
                        // A control word counts as one skipped character.
                        skip_chars -= 1;
                        continue;
                    }
                    flush(&mut pending, &mut sink, &st, enc);
                    match word {
                        "ansicpg" => enc = codepage(param.unwrap_or(1252)),
                        "mac" => enc = codepage(10000),
                        "uc" => st.uc = param.unwrap_or(1).clamp(0, 8) as usize,
                        "par" | "sect" => {
                            if st.dest == Dest::Body {
                                let p = std::mem::take(&mut sink.para);
                                if st.in_table {
                                    sink.para = p;
                                    sink.para.push(' ');
                                } else {
                                    sink.flush_table();
                                    sink.body.push(Block::Para(p));
                                }
                            } else {
                                push(&mut sink, st.eff(), "\n");
                            }
                        }
                        "line" => push(&mut sink, st.eff(), "\n"),
                        "tab" => push(&mut sink, st.eff(), "\t"),
                        "emdash" => push(&mut sink, st.eff(), "—"),
                        "endash" => push(&mut sink, st.eff(), "–"),
                        "bullet" => push(&mut sink, st.eff(), "•"),
                        "lquote" => push(&mut sink, st.eff(), "‘"),
                        "rquote" => push(&mut sink, st.eff(), "’"),
                        "ldblquote" => push(&mut sink, st.eff(), "“"),
                        "rdblquote" => push(&mut sink, st.eff(), "”"),
                        "intbl" => st.in_table = true,
                        "deleted" => st.deleted = param != Some(0),
                        "plain" => st.deleted = false,
                        "pard" => st.in_table = false,
                        "cell" | "nestcell" => {
                            if st.dest == Dest::Body {
                                let c = std::mem::take(&mut sink.para);
                                sink.cells.push(c);
                            } else {
                                push(&mut sink, st.eff(), " | ");
                            }
                        }
                        "row" | "nestrow" => {
                            if st.dest == Dest::Body {
                                let c = std::mem::take(&mut sink.cells);
                                if !c.is_empty() {
                                    sink.rows.push(c);
                                }
                            } else {
                                push(&mut sink, st.eff(), "\n");
                            }
                        }
                        "header" | "headerl" | "headerr" | "headerf" if at_start => st.dest = Dest::Header,
                        "footer" | "footerl" | "footerr" | "footerf" if at_start => st.dest = Dest::Footer,
                        "footnote" if at_start => st.dest = Dest::Footnote,
                        "annotation" if at_start => st.dest = Dest::Comment,
                        "encryption" | "passwordhash" => {}
                        w if at_start && (skip_destination(w) || ignorable) => st.dest = Dest::Skip,
                        _ => {}
                    }
                    continue;
                }
                // Control symbols.
                i += 1;
                match c {
                    b'\'' => {
                        if let Some(h) = bytes
                            .get(i..i + 2)
                            .and_then(|h| std::str::from_utf8(h).ok())
                            .and_then(|h| u8::from_str_radix(h, 16).ok())
                        {
                            i += 2;
                            if skip_chars > 0 {
                                skip_chars -= 1;
                            } else if st.eff() != Dest::Skip {
                                pending.push(h);
                            }
                        }
                    }
                    b'*' => {
                        ignorable_next = true;
                        continue;
                    }
                    b'~' => push(&mut sink, st.eff(), "\u{A0}"),
                    b'_' => push(&mut sink, st.eff(), "-"),
                    b'-' => {}
                    b'\n' | b'\r' => {
                        if st.dest == Dest::Body && !st.in_table {
                            flush(&mut pending, &mut sink, &st, enc);
                            sink.flush_table();
                            let p = std::mem::take(&mut sink.para);
                            sink.body.push(Block::Para(p));
                        }
                    }
                    b'\\' | b'{' | b'}' => {
                        if skip_chars > 0 {
                            skip_chars -= 1;
                        } else if st.eff() != Dest::Skip {
                            pending.push(c);
                        }
                    }
                    _ => {}
                }
                group_start = false;
                continue;
            }
            b'\r' | b'\n' => {
                i += 1;
                continue;
            }
            _ => {
                group_start = false;
                if skip_chars > 0 {
                    skip_chars -= 1;
                } else if st.eff() != Dest::Skip {
                    pending.push(b);
                }
                i += 1;
            }
        }
    }
    flush(&mut pending, &mut sink, &st, enc);
    sink.flush_table();
    let p = std::mem::take(&mut sink.para);
    sink.body.push(Block::Para(p));
    Ok(Parsed { sink })
}

/// Converts an RTF file.
pub fn convert(ctx: &Ctx, out: &mut Out) -> CResult<Conversion> {
    if !ctx.bytes.starts_with(b"{\\rtf") {
        return Err(ConvertError::malformed("not RTF: no {\\rtf header"));
    }
    let p = parse(ctx.bytes)?;
    let mut seen_hf: Vec<String> = Vec::new();
    for (d, t) in &p.sink.side {
        if *d == Dest::Header && !seen_hf.contains(t) {
            out.block(ElementKind::Header, t)?;
            seen_hf.push(t.clone());
        }
    }
    for b in &p.sink.body {
        match b {
            Block::Para(t) => out.paragraph(t)?,
            Block::Table(rows) => out.table(rows, false, None)?,
        }
    }
    for (d, t) in &p.sink.side {
        match d {
            Dest::Footnote => {
                out.block(ElementKind::Footnote, t)?;
            }
            Dest::Comment => {
                out.block(ElementKind::Comment, t)?;
            }
            _ => {}
        }
    }
    for (d, t) in &p.sink.side {
        if *d == Dest::Footer && !seen_hf.contains(t) {
            out.block(ElementKind::Footer, t)?;
            seen_hf.push(t.clone());
        }
    }
    Ok(Conversion::default())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::emit::Collected;

    fn run(rtf: &[u8]) -> Collected {
        let mut c = Collected::default();
        let p = parse(rtf).unwrap();
        let mut out = Out::new(&mut c, 1 << 20);
        for b in &p.sink.body {
            match b {
                Block::Para(t) => out.paragraph(t).unwrap(),
                Block::Table(r) => out.table(r, false, None).unwrap(),
            }
        }
        for (d, t) in &p.sink.side {
            let k = match d {
                Dest::Header => ElementKind::Header,
                Dest::Footer => ElementKind::Footer,
                Dest::Footnote => ElementKind::Footnote,
                _ => ElementKind::Comment,
            };
            out.block(k, t).unwrap();
        }
        drop(out);
        c
    }

    #[test]
    fn text_codepages_unicode_tables_and_destinations() {
        let rtf = br"{\rtf1\ansi\ansicpg1250\deff0{\fonttbl{\f0 Times;}}{\*\generator X;}{\header Head text\par}{\footer Foot \'b3\par}
\f0 Magazyn w \'a3odzi, \u379?aneta.\par
Note{\footnote Fn body.}.\par
\trowd\cellx100\cellx200\intbl A\cell B\cell\row
\pard After{\*\annotation Reviewer says hi}.\par
{\field{\*\fldinst HYPERLINK x}{\fldrslt Link text}}\par}";
        let c = run(rtf);
        let paras = c.texts_of("paragraph");
        assert_eq!(paras, vec!["Magazyn w Łodzi, Żaneta.", "Note.", "After.", "Link text"]);
        assert_eq!(c.texts_of("table"), vec!["A | B"]);
        assert_eq!(c.texts_of("header"), vec!["Head text"]);
        assert_eq!(c.texts_of("footer"), vec!["Foot ł"]);
        assert_eq!(c.texts_of("footnote"), vec!["Fn body."]);
        assert_eq!(c.texts_of("comment"), vec!["Reviewer says hi"]);
    }
}
