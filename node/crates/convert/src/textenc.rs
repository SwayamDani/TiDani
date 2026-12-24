//! Text decoding with an honest confidence.
//!
//! Order: byte-order marks (UTF-8, UTF-16 LE/BE, UTF-32 LE/BE); BOM-less
//! UTF-32 and UTF-16 by the parity of NUL bytes; strict UTF-8; then
//! `chardetng` (Firefox's detector) for legacy encodings. The detector gives
//! no confidence, so this module scores the decoded text's plausibility and
//! compares it with the other common legacy encodings: when another
//! encoding yields different text that looks as plausible, the result is
//! [`Confidence::Low`] and says so. Nothing is decoded silently: every
//! result carries an [`EncodingReport`].

use encoding_rs::Encoding;

use crate::outcome::{Confidence, EncodingReport};

/// Decoded text and how.
#[derive(Debug, Clone)]
pub struct Decoded {
    /// The text, without a BOM.
    pub text: String,
    /// How it was decoded.
    pub report: EncodingReport,
    /// The text is byte-identical to the input (UTF-8 or ASCII, no BOM).
    pub identical: bool,
}

fn report(name: &str, method: &str, confidence: Confidence, replacements: u64) -> EncodingReport {
    EncodingReport { name: name.to_string(), method: method.to_string(), confidence, replacements }
}

fn count_replacements(s: &str) -> u64 {
    s.chars().filter(|&c| c == '\u{FFFD}').count() as u64
}

fn decode_utf32(bytes: &[u8], le: bool) -> String {
    let mut out = String::with_capacity(bytes.len() / 4);
    for c in bytes.chunks(4) {
        if c.len() < 4 {
            out.push('\u{FFFD}');
            break;
        }
        let v = if le {
            u32::from_le_bytes([c[0], c[1], c[2], c[3]])
        } else {
            u32::from_be_bytes([c[0], c[1], c[2], c[3]])
        };
        out.push(char::from_u32(v).unwrap_or('\u{FFFD}'));
    }
    out
}

fn decode_with(enc: &'static Encoding, bytes: &[u8]) -> String {
    enc.decode_without_bom_handling(bytes).0.into_owned()
}

/// BOM-less UTF-32 or UTF-16 by where the NUL bytes sit. Returns
/// `(name, little_endian, width)`.
fn sniff_wide(bytes: &[u8]) -> Option<(&'static str, bool, usize)> {
    let sample = &bytes[..bytes.len().min(8192)];
    if sample.len() < 8 {
        return None;
    }
    // UTF-32: three NULs of every four for ASCII-range text.
    if sample.len().is_multiple_of(4) || bytes.len().is_multiple_of(4) {
        let quads = sample.len() / 4;
        let mut le = 0;
        let mut be = 0;
        for q in sample.as_chunks::<4>().0 {
            if q[2] == 0 && q[3] == 0 && q[0] != 0 {
                le += 1;
            }
            if q[0] == 0 && q[1] == 0 && q[3] != 0 {
                be += 1;
            }
        }
        if quads > 0 && le * 10 >= quads * 9 {
            return Some(("UTF-32LE", true, 4));
        }
        if quads > 0 && be * 10 >= quads * 9 {
            return Some(("UTF-32BE", false, 4));
        }
    }
    let pairs = sample.len() / 2;
    let mut even = 0;
    let mut odd = 0;
    for p in sample.as_chunks::<2>().0 {
        if p[0] == 0 {
            even += 1;
        }
        if p[1] == 0 {
            odd += 1;
        }
    }
    // Text in a Latin script as UTF-16 has a NUL in nearly every other
    // byte; require a clear majority on one side and almost none on the
    // other. CJK-only UTF-16 without a BOM has few NULs and is not found
    // here; the detector does not know UTF-16 either, so such a file is
    // decoded as something else with low confidence or refused as binary.
    if odd * 10 >= pairs * 4 && even * 50 <= pairs {
        return Some(("UTF-16LE", true, 2));
    }
    if even * 10 >= pairs * 4 && odd * 50 <= pairs {
        return Some(("UTF-16BE", false, 2));
    }
    None
}

/// Whether the bytes look like text at all: no NULs (outside UTF-16/32,
/// which [`decode`] finds first) and few C0 control bytes.
pub fn looks_binary(bytes: &[u8]) -> bool {
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF])
        || bytes.starts_with(&[0xFF, 0xFE])
        || bytes.starts_with(&[0xFE, 0xFF])
        || sniff_wide(bytes).is_some()
    {
        return false;
    }
    let sample = &bytes[..bytes.len().min(8192)];
    if sample.contains(&0) {
        return true;
    }
    let controls =
        sample.iter().filter(|&&b| b < 0x20 && !matches!(b, b'\n' | b'\r' | b'\t' | 0x0C | 0x1B | 0x08)).count();
    controls * 100 > sample.len().max(1) * 2
}

/// Decodes bytes of unknown encoding.
pub fn decode(bytes: &[u8]) -> Decoded {
    // Byte-order marks. UTF-32 LE before UTF-16 LE: FF FE 00 00.
    if bytes.starts_with(&[0xFF, 0xFE, 0, 0]) {
        let text = decode_utf32(&bytes[4..], true);
        let r = count_replacements(&text);
        return Decoded { text, report: report("UTF-32LE", "bom", Confidence::Certain, r), identical: false };
    }
    if bytes.starts_with(&[0, 0, 0xFE, 0xFF]) {
        let text = decode_utf32(&bytes[4..], false);
        let r = count_replacements(&text);
        return Decoded { text, report: report("UTF-32BE", "bom", Confidence::Certain, r), identical: false };
    }
    if let Some((enc, bom_len)) = Encoding::for_bom(bytes) {
        let text = decode_with(enc, &bytes[bom_len..]);
        let r = count_replacements(&text);
        return Decoded { text, report: report(enc.name(), "bom", Confidence::Certain, r), identical: false };
    }
    if let Some((name, le, width)) = sniff_wide(bytes) {
        let text = if width == 4 {
            decode_utf32(bytes, le)
        } else if le {
            decode_with(encoding_rs::UTF_16LE, bytes)
        } else {
            decode_with(encoding_rs::UTF_16BE, bytes)
        };
        let r = count_replacements(&text);
        let conf = if r == 0 { Confidence::High } else { Confidence::Low };
        return Decoded { text, report: report(name, "utf16-heuristic", conf, r), identical: false };
    }
    match std::str::from_utf8(bytes) {
        Ok(s) => {
            let ascii = bytes.is_ascii();
            return Decoded {
                text: s.to_string(),
                report: report(
                    if ascii { "ASCII" } else { "UTF-8" },
                    if ascii { "ascii" } else { "utf8" },
                    Confidence::Certain,
                    0,
                ),
                identical: true,
            };
        }
        Err(e) => {
            // A file cut inside its last character is still UTF-8.
            if e.error_len().is_none() && e.valid_up_to() + 4 > bytes.len() && !bytes[..e.valid_up_to()].is_ascii() {
                let text = String::from_utf8_lossy(bytes).into_owned();
                return Decoded { text, report: report("UTF-8", "utf8", Confidence::High, 1), identical: false };
            }
            // Mostly valid UTF-8 with a few stray bytes: count multi-byte
            // sequences against errors.
            let (good, bad) = utf8_evidence(bytes);
            if good >= 8 && bad * 50 <= good {
                let text = String::from_utf8_lossy(bytes).into_owned();
                let r = count_replacements(&text);
                return Decoded { text, report: report("UTF-8", "utf8", Confidence::Medium, r), identical: false };
            }
        }
    }
    detect_legacy(bytes)
}

/// (valid multi-byte sequences, invalid bytes).
fn utf8_evidence(bytes: &[u8]) -> (usize, usize) {
    let mut good = 0;
    let mut bad = 0;
    let mut rest = bytes;
    loop {
        match std::str::from_utf8(rest) {
            Ok(s) => {
                good += s.chars().filter(|c| !c.is_ascii()).count();
                break;
            }
            Err(e) => {
                let (valid, after) = rest.split_at(e.valid_up_to());
                good += std::str::from_utf8(valid).map(|s| s.chars().filter(|c| !c.is_ascii()).count()).unwrap_or(0);
                let skip = e.error_len().unwrap_or(after.len()).max(1);
                bad += skip;
                if skip >= after.len() {
                    break;
                }
                rest = &after[skip..];
            }
        }
    }
    (good, bad)
}

/// Regional hints the detector is re-asked with (one per legacy family).
const HINT_TLDS: [&str; 12] = ["cz", "pl", "ru", "ua", "gr", "tr", "il", "lt", "th", "jp", "cn", "tw"];

/// Legacy encodings compared with the detector's guess.
fn alternatives() -> [&'static Encoding; 16] {
    use encoding_rs::*;
    [
        WINDOWS_1252,
        WINDOWS_1250,
        WINDOWS_1251,
        KOI8_R,
        IBM866,
        ISO_8859_2,
        WINDOWS_1253,
        WINDOWS_1254,
        WINDOWS_1255,
        WINDOWS_1256,
        WINDOWS_1257,
        WINDOWS_874,
        SHIFT_JIS,
        EUC_KR,
        GBK,
        BIG5,
    ]
}

/// Symbols that real text glues to letters and numbers.
const COMMON_SYMBOLS: &str = "°µ€£¥§©®±×÷²³¹‰′″–—‘’“”„«»…·•";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Script {
    Latin,
    Greek,
    Cyrillic,
    Hebrew,
    Arabic,
    Thai,
    Cjk,
    Hangul,
    Other,
}

fn script(c: char) -> Script {
    match c as u32 {
        0x41..=0x5A | 0x61..=0x7A | 0xC0..=0x24F | 0x1E00..=0x1EFF => Script::Latin,
        0x370..=0x3FF => Script::Greek,
        0x400..=0x52F => Script::Cyrillic,
        0x590..=0x5FF => Script::Hebrew,
        0x600..=0x6FF => Script::Arabic,
        0xE00..=0xE7F => Script::Thai,
        0x3040..=0x30FF | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0xFF66..=0xFF9F => Script::Cjk,
        0xAC00..=0xD7AF | 0x1100..=0x11FF | 0x3130..=0x318F => Script::Hangul,
        _ => Script::Other,
    }
}

/// Plausibility of decoded text in 0..=1, judged on its non-ASCII
/// characters: letters inside words of one script, with sane case, score;
/// control characters, replacement characters, symbols inside words, mixed
/// scripts and case flips inside a word cost.
pub fn plausibility(text: &str) -> f64 {
    let mut total = 0.0f64;
    let mut bad = 0.0f64;
    for word in text.split(|c: char| c.is_whitespace() || c.is_ascii_punctuation() && c != '\'') {
        if word.is_ascii() || word.is_empty() {
            continue;
        }
        let mut first_script = None;
        let mut mixed = false;
        let mut lower_seen = false;
        let mut flips = 0;
        let mut na = 0.0;
        let mut word_bad = 0.0;
        let letters = word.chars().filter(|c| c.is_alphabetic()).count();
        let chars: Vec<char> = word.chars().collect();
        for (i, &c) in chars.iter().enumerate() {
            if !c.is_ascii() {
                na += 1.0;
                let lower = |j: Option<&char>| j.is_some_and(|c| c.is_ascii_lowercase());
                let sandwiched = lower(i.checked_sub(1).and_then(|j| chars.get(j))) || lower(chars.get(i + 1));
                if c == '\u{FFFD}' || c.is_control() || ('\u{80}'..='\u{9F}').contains(&c) {
                    word_bad += 3.0;
                } else if sandwiched && matches!(script(c), Script::Cjk | Script::Hangul) {
                    // A double-byte character glued to lower-case Latin:
                    // an 8-bit text read as a CJK encoding.
                    word_bad += 1.0;
                } else if !c.is_alphanumeric() && !COMMON_SYMBOLS.contains(c) && letters > 0 && chars.len() > 1 {
                    // A symbol glued to letters (Ã©, Ð¾, ˜A).
                    word_bad += 1.0;
                }
            }
            if c.is_alphabetic() {
                let s = script(c);
                if s != Script::Other {
                    match first_script {
                        None => first_script = Some(s),
                        Some(f) if f != s && !(f == Script::Cjk || s == Script::Cjk) => mixed = true,
                        _ => {}
                    }
                }
                if c.is_lowercase() {
                    lower_seen = true;
                } else if c.is_uppercase() && lower_seen {
                    flips += 1;
                }
            }
        }
        if mixed {
            word_bad += na;
        }
        if flips > 0 {
            word_bad += (flips as f64).min(na);
        }
        total += na;
        bad += word_bad.min(na);
    }
    if total == 0.0 {
        return 1.0;
    }
    (1.0 - bad / total).clamp(0.0, 1.0)
}

fn detect_legacy(bytes: &[u8]) -> Decoded {
    let mut det = chardetng::EncodingDetector::new(chardetng::Iso2022JpDetection::Allow);
    det.feed(bytes, true);
    let guess = det.guess(None, chardetng::Utf8Detection::Deny);
    let (cow, errors) = guess.decode_without_bom_handling(bytes);
    let text = cow.into_owned();
    let replacements = count_replacements(&text);
    let score = plausibility(&text);
    let evidence = text.chars().filter(|c| !c.is_ascii()).count();
    // Stability: the detector weighs a top-level-domain hint against the
    // bytes. A guess that a regional hint flips to an encoding giving
    // different, equally plausible text rests on weak evidence.
    let mut flipped = false;
    for tld in HINT_TLDS {
        let alt = det.guess(Some(tld.as_bytes()), chardetng::Utf8Detection::Deny);
        if alt == guess {
            continue;
        }
        let (alt_text, had_errors) = alt.decode_without_bom_handling(bytes);
        if had_errors || alt_text == text {
            continue;
        }
        if plausibility(&alt_text) + 0.25 >= score {
            flipped = true;
        }
    }
    // Gross failure check against the common legacy encodings: another
    // decoding that is clearly more plausible means the guess is wrong.
    let rival = alternatives()
        .into_iter()
        .filter(|&alt| alt != guess)
        .filter_map(|alt| {
            let (t, e) = alt.decode_without_bom_handling(bytes);
            (!e && t != text).then(|| plausibility(&t))
        })
        .fold(0.0f64, f64::max);
    let confidence = if errors || replacements > 0 || score < 0.8 || rival > score + 0.1 {
        Confidence::Low
    } else if evidence < 8 || flipped {
        Confidence::Medium
    } else {
        Confidence::High
    };
    Decoded { text, report: report(guess.name(), "detector", confidence, replacements), identical: false }
}

/// Decodes with a declared label (RTF `\ansicpg`, a MIME charset, an HTML
/// meta charset), falling back to [`decode`] if the label is unknown.
pub fn decode_declared(bytes: &[u8], label: &str) -> Decoded {
    match Encoding::for_label(label.trim().as_bytes()) {
        Some(enc) => {
            let (text, _, _) = enc.decode(bytes);
            let text = text.into_owned();
            let r = count_replacements(&text);
            let conf = if r == 0 { Confidence::High } else { Confidence::Low };
            Decoded { identical: false, text, report: report(enc.name(), "declared", conf, r) }
        }
        None => decode(bytes),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn enc(name: &str, s: &str) -> Vec<u8> {
        Encoding::for_label(name.as_bytes()).map(|e| e.encode(s).0.into_owned()).unwrap_or_default()
    }

    #[test]
    fn boms_and_wide_encodings() {
        let s = "Memo: the Ravenscar depot will switch on 1 October.";
        let mut le = vec![0xFF, 0xFE];
        let mut le_raw = Vec::new();
        for u in s.encode_utf16() {
            le_raw.extend_from_slice(&u.to_le_bytes());
        }
        le.extend_from_slice(&le_raw);
        let d = decode(&le);
        assert_eq!(
            (d.text.as_str(), d.report.name.as_str(), d.report.confidence),
            (s, "UTF-16LE", Confidence::Certain)
        );
        let d = decode(&le_raw);
        assert_eq!((d.text.as_str(), d.report.name.as_str()), (s, "UTF-16LE"));
        let be: Vec<u8> = s.encode_utf16().flat_map(|u| u.to_be_bytes()).collect();
        assert_eq!(decode(&be).text, s);
        let u32le: Vec<u8> = s.chars().flat_map(|c| (c as u32).to_le_bytes()).collect();
        assert_eq!(decode(&u32le).report.name, "UTF-32LE");
        assert_eq!(decode(&u32le).text, s);
        let mut bom32 = vec![0, 0, 0xFE, 0xFF];
        bom32.extend(s.chars().flat_map(|c| (c as u32).to_be_bytes()));
        assert_eq!(decode(&bom32).text, s);
        let mut utf8bom = vec![0xEF, 0xBB, 0xBF];
        utf8bom.extend_from_slice("Grüße".as_bytes());
        let d = decode(&utf8bom);
        assert_eq!((d.text.as_str(), d.identical), ("Grüße", false));
    }

    #[test]
    fn utf8_and_ascii_are_certain_and_identical() {
        let d = decode("Grüße aus Köln".as_bytes());
        assert!(d.identical);
        assert_eq!(d.report.confidence, Confidence::Certain);
        assert_eq!(decode(b"plain").report.name, "ASCII");
    }

    #[test]
    fn legacy_encodings_decode() {
        let cases = [
            ("windows-1252", "Prüfbericht Nr. 77: Die Kühlhalle in Großröhrsdorf hielt am Mittwoch nur 9 °C statt 4 °C. Verantwortlich ist Jörg Weißhäupl.\n"),
            ("iso-8859-1", "Note de service : la cantine de Saint-Étienne-du-Grès ferme à 14 h 30 le vendredi. Responsable : Hélène Garçon-Lefèvre.\n"),
            ("shift_jis", "連絡事項：北浜倉庫の棚卸しは十一月八日に行います。担当は森田慎吾です。\n"),
            ("koi8-r", "Склад в Озёрске закрывается на ремонт с 3 по 17 марта. Ответственный: Глеб Ростовцев.\n"),
            ("windows-1250", "Raport: magazyn w Łodzi przyjął 2 450 palet w październiku. Kierownik zmiany: Żaneta Wróblewska.\n"),
        ];
        for (name, s) in cases {
            let d = decode(&enc(name, s));
            assert_eq!(d.text, s, "{name} decoded as {:?}", d.report);
            assert!(d.report.confidence >= Confidence::Medium, "{name}: {:?}", d.report);
        }
    }

    #[test]
    fn plausibility_prefers_the_right_decoding() {
        let s = "Склад в Озёрске закрывается на ремонт";
        let bytes = enc("koi8-r", s);
        let wrong = encoding_rs::WINDOWS_1251.decode_without_bom_handling(&bytes).0;
        assert!(plausibility(s) > plausibility(&wrong) + 0.3, "{wrong}");
        let mojibake = "GrÃ¼ÃŸe aus KÃ¶ln";
        assert!(plausibility(mojibake) < 0.5);
    }

    #[test]
    fn binary_is_recognised() {
        assert!(looks_binary(&[0x7F, b'E', b'L', b'F', 0, 0, 1, 2]));
        assert!(!looks_binary(b"hello\nworld"));
    }
}
