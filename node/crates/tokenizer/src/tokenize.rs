//! Normalisation, segmentation, identifier splitting and bigrams.
//! The rules are written out in the crate README; this file is their
//! implementation and `tests/vectors.json` their contract.

use crate::classify::is_identifier_like;
use unicode_normalization::UnicodeNormalization;
use unicode_segmentation::UnicodeSegmentation;

/// Terms longer than this many UTF-8 bytes (after folding) are dropped:
/// they are blobs, not words, and would only bloat the index.
pub const MAX_TERM_BYTES: usize = 128;

/// One output term.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Token {
    /// The normalised, case-folded term.
    pub term: String,
    /// Byte offset of the term's source text in [`normalize`]`(input)`.
    /// For an identifier's whole token this spans the entire identifier.
    pub start: usize,
    /// End byte offset (exclusive), same coordinates as `start`.
    pub end: usize,
    /// [`is_identifier_like`] of the term's source text (original case).
    pub rare: bool,
}

/// Unicode NFKC. All offsets refer to this form of the input.
pub fn normalize(text: &str) -> String {
    let stripped: String = text.chars().filter(|&c| !is_invisible(c)).collect();
    stripped.nfkc().collect()
}

/// Invisible formatting characters that never belong to a term: soft hyphen,
/// ZWNJ, ZWJ, directional marks and isolates, word joiner, BOM, Mongolian
/// vowel separator. They are removed (not replaced by a space) so that
/// "soft\u{ad}hyphen" is the word "softhyphen". The zero width space
/// U+200B is not in this list: it is a word break.
fn is_invisible(c: char) -> bool {
    matches!(c as u32,
        0xAD | 0x180E | 0x200C..=0x200F | 0x202A..=0x202E | 0x2060 | 0x2066..=0x2069 | 0xFEFF)
}

/// Case folding for terms: NFKC, Unicode full default case fold, NFKC again.
/// Idempotent. `"Straße"` becomes `"strasse"`.
pub fn fold(text: &str) -> String {
    let a = normalize(text);
    let b = caseless::default_case_fold_str(&a);
    b.nfkc().collect()
}

/// Tokenise document text. Terms come in text order with repeats kept (so
/// callers can count them); an identifier's whole token comes before its
/// parts.
pub fn tokenize_document(text: &str) -> Vec<Token> {
    tokenize_impl(text)
}

/// Tokenise query text. Exactly the document rules, then each term kept once
/// (first occurrence). `set(query terms) == set(document terms)` always.
pub fn tokenize_query(text: &str) -> Vec<Token> {
    let mut seen = std::collections::HashSet::new();
    tokenize_impl(text).into_iter().filter(|t| seen.insert(t.term.clone())).collect()
}

// ---------------------------------------------------------------------------

/// Characters written without spaces between words: Han, kana, Thai, Lao,
/// Khmer, Myanmar and Bopomofo. Runs of these become bigrams.
fn is_nospace(c: char) -> bool {
    let u = c as u32;
    matches!(u,
        0x3005..=0x3007
        | 0x3040..=0x309F
        | 0x30A1..=0x30FA
        | 0x30FC..=0x30FF
        | 0x3100..=0x312F
        | 0x31A0..=0x31BF
        | 0x31F0..=0x31FF
        | 0x3400..=0x4DBF
        | 0x4E00..=0x9FFF
        | 0xF900..=0xFAFF
        | 0x20000..=0x323AF
        | 0x0E01..=0x0E3A
        | 0x0E40..=0x0E4E
        | 0x0E81..=0x0EDF
        | 0x1000..=0x109F
        | 0x1780..=0x17D3
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// Letters or digits in a script that uses spaces.
    Word,
    /// A run of no-space-script characters.
    NoSpace,
    /// Anything else: spaces, punctuation, symbols.
    Sep,
}

struct Piece {
    start: usize,
    end: usize,
    kind: Kind,
}

fn pieces(norm: &str) -> Vec<Piece> {
    let mut out: Vec<Piece> = Vec::new();
    for (off, seg) in norm.split_word_bound_indices() {
        // Split the UAX #29 segment where it crosses between scripts that use
        // spaces and those that do not, and cut out whitespace and control
        // characters (a combining mark can glue them to a neighbour), so
        // "abc中文" is two pieces and "\t\u{d3e}" never starts a word with a tab.
        let class = |c: char| -> u8 {
            if c.is_whitespace() || c.is_control() {
                2
            } else {
                u8::from(is_nospace(c))
            }
        };
        let mut cuts: Vec<(usize, usize, u8)> = Vec::new();
        let mut run_start = 0usize;
        let mut run_class: Option<u8> = None;
        for (i, c) in seg.char_indices() {
            let k = class(c);
            match run_class {
                Some(prev) if prev != k => {
                    cuts.push((run_start, i, prev));
                    run_start = i;
                    run_class = Some(k);
                }
                None => run_class = Some(k),
                _ => {}
            }
        }
        if let Some(k) = run_class {
            cuts.push((run_start, seg.len(), k));
        }
        for (s, e, k) in cuts {
            let text = &seg[s..e];
            let kind = match k {
                2 => Kind::Sep,
                1 => Kind::NoSpace,
                _ if text.chars().any(char::is_alphanumeric) => Kind::Word,
                _ => Kind::Sep,
            };
            let (start, end) = (off + s, off + e);
            match out.last_mut() {
                Some(last) if kind != Kind::Word && last.kind == kind && last.end == start => {
                    last.end = end;
                }
                _ => out.push(Piece { start, end, kind }),
            }
        }
    }
    out
}

/// Single characters that join two word pieces into one identifier-like run
/// ("kebab-case", "a@b", "src/lib", "1.a").
fn is_glue(text: &str) -> bool {
    let mut it = text.chars();
    matches!(
        (it.next(), it.next(), it.next()),
        (Some('-' | '\u{2010}' | '@' | '/' | '\\' | '.' | '_' | ':'), None, _) | (Some(':'), Some(':'), None)
    )
}

/// Characters at which a run is cut into parts. Apostrophes are "weak": they
/// cut, but do not make the whole run an identifier.
fn is_split(c: char) -> bool {
    matches!(c, '_' | '.' | ',' | ':' | ';' | '\u{B7}' | '-' | '\u{2010}' | '@' | '/' | '\\')
}

fn is_apostrophe(c: char) -> bool {
    matches!(c, '\'' | '\u{2019}')
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Cls {
    Upper,
    Lower,
    Alpha,
    Digit,
    Other,
}

fn cls(c: char) -> Cls {
    if c.is_uppercase() {
        Cls::Upper
    } else if c.is_lowercase() {
        Cls::Lower
    } else if c.is_numeric() {
        Cls::Digit
    } else if c.is_alphabetic() {
        Cls::Alpha
    } else {
        Cls::Other
    }
}

fn is_letter(c: Cls) -> bool {
    matches!(c, Cls::Upper | Cls::Lower | Cls::Alpha)
}

fn tokenize_impl(text: &str) -> Vec<Token> {
    let norm = normalize(text);
    let ps = pieces(&norm);
    let mut out = Vec::new();
    let mut i = 0;
    while i < ps.len() {
        match ps[i].kind {
            Kind::Sep => i += 1,
            Kind::NoSpace => {
                bigrams(&norm, ps[i].start, ps[i].end, &mut out);
                i += 1;
            }
            Kind::Word => {
                let start = ps[i].start;
                let mut end = ps[i].end;
                i += 1;
                while i + 1 < ps.len()
                    && ps[i].kind == Kind::Sep
                    && is_glue(&norm[ps[i].start..ps[i].end])
                    && ps[i + 1].kind == Kind::Word
                {
                    end = ps[i + 1].end;
                    i += 2;
                }
                run(&norm, start, end, &mut out);
            }
        }
    }
    out
}

fn push(out: &mut Vec<Token>, surface: &str, start: usize, end: usize) {
    let term = fold(surface);
    if term.is_empty() || term.len() > MAX_TERM_BYTES {
        return;
    }
    out.push(Token { term, start, end, rare: is_identifier_like(surface) });
}

/// Overlapping character bigrams; a lone character is kept as itself.
fn bigrams(norm: &str, start: usize, end: usize, out: &mut Vec<Token>) {
    let idx: Vec<usize> = norm[start..end].char_indices().map(|(i, _)| start + i).collect();
    if idx.len() == 1 {
        out.push(Token { term: fold(&norm[start..end]), start, end, rare: false });
        return;
    }
    for w in 0..idx.len() - 1 {
        let s = idx[w];
        let e = if w + 2 < idx.len() { idx[w + 2] } else { end };
        out.push(Token { term: fold(&norm[s..e]), start: s, end: e, rare: false });
    }
}

/// `1,234,567` or `1,234.50`: digits in groups of three.
fn grouped_number(s: &str) -> bool {
    let int = s.split('.').next().unwrap_or("");
    if s.matches('.').count() > 1 || !s.contains(',') {
        return false;
    }
    let groups: Vec<&str> = int.split(',').collect();
    let first = groups[0];
    let frac_ok = s.split('.').nth(1).is_none_or(|f| !f.is_empty() && f.bytes().all(|b| b.is_ascii_digit()));
    frac_ok
        && (1..=3).contains(&first.len())
        && first.bytes().all(|b| b.is_ascii_digit())
        && groups[1..].iter().all(|g| g.len() == 3 && g.bytes().all(|b| b.is_ascii_digit()))
}

/// Emit the terms of one run of word pieces (possibly glued by `-`, `@`, ...).
fn run(norm: &str, start: usize, end: usize, out: &mut Vec<Token>) {
    let text = &norm[start..end];
    if grouped_number(text) {
        let stripped: String = text.chars().filter(|&c| c != ',').collect();
        push(out, &stripped, start, end);
        return;
    }

    // Cut into parts.
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut parts: Vec<(usize, usize)> = Vec::new();
    let mut strong_cut = false;
    let mut had_apostrophe = false;
    let mut cur: Option<usize> = None;
    for (n, &(off, c)) in chars.iter().enumerate() {
        if is_split(c) || is_apostrophe(c) {
            if let Some(s) = cur.take() {
                parts.push((s, off));
            }
            if is_apostrophe(c) {
                had_apostrophe = true;
            } else {
                strong_cut = true;
            }
            continue;
        }
        if let Some(s) = cur {
            let prev = cls(chars[n - 1].1);
            let now = cls(c);
            let next = chars.get(n + 1).map(|&(_, x)| cls(x));
            let boundary = matches!((prev, now), (Cls::Lower, Cls::Upper))
                || (prev == Cls::Upper && now == Cls::Upper && next == Some(Cls::Lower))
                || (is_letter(prev) && now == Cls::Digit)
                || (prev == Cls::Digit && is_letter(now));
            if boundary {
                parts.push((s, off));
                cur = Some(off);
                strong_cut = true;
            }
        } else {
            cur = Some(off);
        }
    }
    if let Some(s) = cur {
        parts.push((s, text.len()));
    }
    // Drop parts that hold no letter or digit.
    parts.retain(|&(s, e)| text[s..e].chars().any(char::is_alphanumeric));

    if parts.len() <= 1 && !strong_cut && !had_apostrophe {
        // An ordinary word.
        push(out, text, start, end);
        return;
    }

    // The whole token (apostrophes removed), then the parts.
    let whole_surface: String = text.chars().filter(|&c| !is_apostrophe(c)).collect();
    let whole = fold(&whole_surface);
    push(out, &whole_surface, start, end);
    let multi = parts.len() > 1;
    for (s, e) in parts {
        let surface = &text[s..e];
        let mut it = surface.chars();
        let single_letter = matches!((it.next(), it.next()), (Some(c), None) if c.is_alphabetic());
        if multi && single_letter {
            continue;
        }
        if fold(surface) == whole {
            continue;
        }
        push(out, surface, start + s, start + e);
    }
}
