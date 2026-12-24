//! Format detection: extension plus content sniffing (magic bytes, zip and
//! OLE container inspection, text heuristics), resolved against the
//! registry. Content wins for containers and magic-numbered formats (a
//! `.doc` that is really RTF, an `.xls` that is HTML, a `.docx` that is an
//! encrypted OLE package); the extension wins among text formats, where
//! content cannot tell Markdown from prose.

use std::io::{Cursor, Read};
use std::path::Path;

use crate::outcome::SkipReason;
use crate::registry::{self, ConverterId, FormatId};

/// What detection decided.
#[derive(Debug, Clone, PartialEq)]
pub struct Detection {
    /// The format, when one was recognised.
    pub format: Option<FormatId>,
    /// The converter to run.
    pub converter: ConverterId,
    /// `extension`, `content`, `extension+content` or `fallback`.
    pub by: &'static str,
    /// Disagreements worth recording (extension says one thing, content
    /// another).
    pub note: Option<String>,
    /// Code language, for code files.
    pub language: Option<&'static str>,
    /// Set when the file is to be skipped without running a converter.
    pub skip: Option<(SkipReason, String)>,
}

/// What the bytes say.
#[derive(Debug, Clone, PartialEq)]
enum Sniffed {
    Known(FormatId),
    /// A zip of no known document layout.
    Zip,
    /// An OLE compound file of no known layout.
    Cfb,
    /// An OLE package holding an encrypted OOXML document.
    EncryptedOoxml,
    Executable,
    Text,
    Binary,
}

fn starts_with_ci(hay: &[u8], needle: &[u8]) -> bool {
    hay.len() >= needle.len() && hay[..needle.len()].eq_ignore_ascii_case(needle)
}

fn find_ci(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w.eq_ignore_ascii_case(needle))
}

fn zip_kind(bytes: &[u8]) -> Option<FormatId> {
    let mut z = zip::ZipArchive::new(Cursor::new(bytes)).ok()?;
    if let Ok(mut m) = z.by_name("mimetype") {
        let mut s = String::new();
        let _ = m.by_ref().take(128).read_to_string(&mut s);
        let s = s.trim();
        return match s {
            "application/epub+zip" => Some(FormatId::Epub),
            m if m.starts_with("application/vnd.oasis.opendocument.text") => Some(FormatId::Odt),
            m if m.starts_with("application/vnd.oasis.opendocument.presentation") => Some(FormatId::Odp),
            m if m.starts_with("application/vnd.oasis.opendocument.spreadsheet") => Some(FormatId::Ods),
            _ => None,
        };
    }
    let names: Vec<String> = z.file_names().flatten().map(|n| n.to_ascii_lowercase()).collect();
    let has = |n: &str| names.iter().any(|x| x == n);
    if has("word/document.xml")
        || names.iter().any(|n| n.starts_with("word/") && n.ends_with(".xml") && n.contains("document"))
    {
        Some(FormatId::Docx)
    } else if has("ppt/presentation.xml") {
        Some(FormatId::Pptx)
    } else if has("xl/workbook.xml") {
        Some(FormatId::Xlsx)
    } else if has("xl/workbook.bin") {
        Some(FormatId::Xlsb)
    } else if has("meta-inf/container.xml") {
        Some(FormatId::Epub)
    } else {
        None
    }
}

fn cfb_kind(bytes: &[u8]) -> Sniffed {
    let Ok(c) = cfb::CompoundFile::open(Cursor::new(bytes)) else {
        return Sniffed::Cfb;
    };
    let names: Vec<String> = c.read_root_storage().map(|e| e.name().to_string()).collect();
    let has = |n: &str| names.iter().any(|x| x == n);
    if has("EncryptionInfo") && has("EncryptedPackage") {
        Sniffed::EncryptedOoxml
    } else if has("WordDocument") {
        Sniffed::Known(FormatId::Doc)
    } else if has("Workbook") || has("Book") {
        Sniffed::Known(FormatId::Xls)
    } else if has("PowerPoint Document") {
        Sniffed::Known(FormatId::Ppt)
    } else if has("__properties_version1.0") || names.iter().any(|n| n.starts_with("__substg1.0_")) {
        Sniffed::Known(FormatId::Msg)
    } else {
        Sniffed::Cfb
    }
}

fn is_image(b: &[u8]) -> bool {
    b.starts_with(b"\x89PNG\r\n\x1a\n")
        || b.starts_with(&[0xFF, 0xD8, 0xFF])
        || b.starts_with(b"GIF87a")
        || b.starts_with(b"GIF89a")
        || b.starts_with(b"BM") && b.len() > 14 && b[6..10] == [0, 0, 0, 0]
        || b.starts_with(b"II*\0")
        || b.starts_with(b"MM\0*")
        || b.len() > 12 && &b[..4] == b"RIFF" && &b[8..12] == b"WEBP"
        || b.len() > 12 && &b[4..8] == b"ftyp" && matches!(&b[8..12], b"heic" | b"heix" | b"mif1" | b"avif" | b"heif")
        || b.starts_with(&[0, 0, 1, 0]) && b.len() > 6 && b[4] > 0 && b[5] == 0
}

fn is_archive(b: &[u8]) -> bool {
    b.starts_with(&[0x1F, 0x8B])
        || b.starts_with(&[0xFD, b'7', b'z', b'X', b'Z', 0])
        || b.starts_with(&[0x28, 0xB5, 0x2F, 0xFD])
        || b.starts_with(b"7z\xBC\xAF\x27\x1C")
        || b.starts_with(b"Rar!\x1A\x07")
        || b.starts_with(b"BZh")
        || b.len() > 262 && &b[257..262] == b"ustar"
}

fn is_executable(b: &[u8]) -> bool {
    b.starts_with(b"\x7FELF")
        || b.starts_with(b"MZ")
        || b.starts_with(&[0xCF, 0xFA, 0xED, 0xFE])
        || b.starts_with(&[0xCE, 0xFA, 0xED, 0xFE])
        || b.starts_with(&[0xCA, 0xFE, 0xBA, 0xBE])
        || b.starts_with(b"\0asm")
}

fn sniff(bytes: &[u8]) -> Sniffed {
    let head = &bytes[..bytes.len().min(1024)];
    if find_ci(head, b"%PDF-") {
        return Sniffed::Known(FormatId::Pdf);
    }
    if bytes.starts_with(b"PK\x03\x04") || bytes.starts_with(b"PK\x05\x06") {
        return zip_kind(bytes).map_or(Sniffed::Zip, Sniffed::Known);
    }
    if bytes.starts_with(&[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1]) {
        return cfb_kind(bytes);
    }
    if bytes.starts_with(b"{\\rtf") {
        return Sniffed::Known(FormatId::Rtf);
    }
    if bytes.starts_with(b"PAR1") {
        return Sniffed::Known(FormatId::Parquet);
    }
    if is_image(bytes) {
        return Sniffed::Known(FormatId::Image);
    }
    if is_archive(bytes) {
        return Sniffed::Known(FormatId::Archive);
    }
    if is_executable(bytes) {
        return Sniffed::Executable;
    }
    if crate::textenc::looks_binary(bytes) {
        return Sniffed::Binary;
    }
    Sniffed::Text
}

/// Text heuristics for a file whose extension did not decide.
fn text_kind(bytes: &[u8]) -> Option<FormatId> {
    let head = &bytes[..bytes.len().min(4096)];
    let head = head.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(head);
    let lead = head.iter().position(|b| !b.is_ascii_whitespace()).unwrap_or(head.len());
    let t = &head[lead..];
    if starts_with_ci(t, b"<!doctype html")
        || starts_with_ci(t, b"<html")
        || (starts_with_ci(t, b"<?xml") && find_ci(t, b"<html"))
    {
        return Some(FormatId::Html);
    }
    if t.starts_with(b"{") && find_ci(t, b"\"nbformat\"") && find_ci(head, b"\"cells\"") {
        return Some(FormatId::Ipynb);
    }
    let text = String::from_utf8_lossy(t);
    let mut lines = text.lines();
    let first = lines.next().unwrap_or("");
    let header = |l: &str| {
        l.split_once(':').is_some_and(|(k, _)| {
            matches!(
                k.to_ascii_lowercase().as_str(),
                "from"
                    | "to"
                    | "subject"
                    | "date"
                    | "received"
                    | "message-id"
                    | "mime-version"
                    | "return-path"
                    | "cc"
                    | "reply-to"
                    | "delivered-to"
            )
        })
    };
    if first.starts_with("From ") && text.lines().skip(1).take(10).filter(|l| header(l)).count() >= 2 {
        return Some(FormatId::Mbox);
    }
    if text.lines().take(20).take_while(|l| !l.is_empty()).filter(|l| header(l)).count() >= 3 {
        return Some(FormatId::Eml);
    }
    None
}

fn text_converter(f: FormatId) -> bool {
    matches!(
        registry::format(f).converter,
        ConverterId::Text
            | ConverterId::GenericText
            | ConverterId::Markdown
            | ConverterId::Delimited
            | ConverterId::Html
            | ConverterId::Email
            | ConverterId::Mbox
            | ConverterId::Ipynb
    )
}

fn zip_based(f: FormatId) -> bool {
    matches!(
        f,
        FormatId::Docx
            | FormatId::Pptx
            | FormatId::Xlsx
            | FormatId::Xlsb
            | FormatId::Ods
            | FormatId::Odt
            | FormatId::Odp
            | FormatId::Epub
    )
}

fn cfb_based(f: FormatId) -> bool {
    matches!(f, FormatId::Doc | FormatId::Xls | FormatId::Ppt | FormatId::Msg)
}

fn det(format: Option<FormatId>, by: &'static str) -> Detection {
    let converter = format.map_or(ConverterId::GenericText, |f| registry::format(f).converter);
    Detection { format, converter, by, note: None, language: None, skip: None }
}

/// Detects a file's format from its path and bytes.
pub fn detect(path: &Path, bytes: &[u8]) -> Detection {
    let ext = path.extension().and_then(|e| e.to_str()).map(|e| e.to_ascii_lowercase()).unwrap_or_default();
    let by_ext = registry::by_extension(&ext).map(|s| s.id);
    let mut d = match (sniff(bytes), by_ext) {
        (Sniffed::Known(f), Some(e)) if f == e => det(Some(f), "extension+content"),
        // An .xls that is an .xlsx and the like: same converter.
        (Sniffed::Known(f), Some(e)) if registry::format(f).converter == registry::format(e).converter => {
            det(Some(f), "extension+content")
        }
        (Sniffed::Known(f), e) => {
            let mut d = det(Some(f), "content");
            if let Some(e) = e {
                d.note = Some(format!("extension .{ext} suggests {:?}; content is {:?}", e, f));
            }
            d
        }
        (Sniffed::Zip, Some(e)) if zip_based(e) => det(Some(e), "extension"),
        (Sniffed::Zip, _) => det(Some(FormatId::Archive), "content"),
        (Sniffed::Cfb, Some(e)) if cfb_based(e) => det(Some(e), "extension"),
        (Sniffed::Cfb, e) => {
            let mut d = det(e, "content");
            d.skip = Some((SkipReason::Unsupported, "OLE compound file of an unknown kind".into()));
            d
        }
        (Sniffed::EncryptedOoxml, e) => {
            let mut d = det(e, "content");
            d.skip = Some((SkipReason::Encrypted, "password-protected Office document (encrypted OLE package)".into()));
            d
        }
        (Sniffed::Executable, e) => {
            let mut d = det(e, "content");
            d.skip = Some((SkipReason::Binary, "executable".into()));
            d
        }
        (Sniffed::Binary, Some(e)) if !text_converter(e) => det(Some(e), "extension"),
        (Sniffed::Binary, e) => {
            let mut d = det(e, "content");
            d.skip = Some((SkipReason::Binary, "binary content".into()));
            d
        }
        (Sniffed::Text, Some(e)) if text_converter(e) => det(Some(e), "extension"),
        (Sniffed::Text, e) => match text_kind(bytes) {
            Some(f) => {
                let mut d = det(Some(f), "content");
                if let Some(e) = e {
                    d.note = Some(format!("extension .{ext} suggests {:?}; content is {:?}", e, f));
                }
                d
            }
            None => {
                let mut d = det(Some(FormatId::GenericText), "fallback");
                if let Some(e) = e {
                    d.note = Some(format!("extension .{ext} suggests {:?}; content is text", e));
                }
                d
            }
        },
    };
    if d.format == Some(FormatId::Code) {
        d.language = registry::code_language(&ext);
    }
    if d.skip.is_none() {
        match d.converter {
            ConverterId::None => {
                let f = d.format.map(|f| registry::format(f).name).unwrap_or("unknown");
                d.skip = Some((SkipReason::Unsupported, format!("{f}: no converter")));
            }
            ConverterId::Image => {
                d.skip = Some((SkipReason::NoTextLayer, "image: no text layer (OCR not run)".into()));
            }
            _ => {}
        }
    }
    d
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn zip_with(entries: &[(&str, &str)]) -> Vec<u8> {
        let mut buf = Cursor::new(Vec::new());
        {
            let mut z = zip::ZipWriter::new(&mut buf);
            for (n, c) in entries {
                z.start_file(*n, zip::write::SimpleFileOptions::default()).unwrap();
                z.write_all(c.as_bytes()).unwrap();
            }
            z.finish().unwrap();
        }
        buf.into_inner()
    }

    #[test]
    fn content_beats_extension_for_containers() {
        let d = detect(Path::new("a.doc"), b"{\\rtf1\\ansi hello}");
        assert_eq!((d.format, d.by), (Some(FormatId::Rtf), "content"));
        assert!(d.note.is_some());
        let docx = zip_with(&[("[Content_Types].xml", "<x/>"), ("word/document.xml", "<x/>")]);
        assert_eq!(detect(Path::new("noext"), &docx).format, Some(FormatId::Docx));
        let odt = zip_with(&[("mimetype", "application/vnd.oasis.opendocument.text")]);
        assert_eq!(detect(Path::new("x.zip"), &odt).format, Some(FormatId::Odt));
        let plain = zip_with(&[("a.txt", "x")]);
        let d = detect(Path::new("x.zip"), &plain);
        assert_eq!(d.format, Some(FormatId::Archive));
        assert_eq!(d.skip.map(|s| s.0), Some(SkipReason::Unsupported));
        let d = detect(Path::new("report.xls"), b"<!DOCTYPE html><html><body>x</body></html>");
        assert_eq!(d.format, Some(FormatId::Html));
    }

    #[test]
    fn text_formats_follow_the_extension_and_unknown_text_is_generic() {
        assert_eq!(detect(Path::new("a.md"), b"# hi").format, Some(FormatId::Markdown));
        let d = detect(Path::new("a.rs"), b"fn main() {}");
        assert_eq!((d.format, d.language), (Some(FormatId::Code), Some("rust")));
        let d = detect(Path::new("notes.zzq"), b"some words");
        assert_eq!((d.format, d.converter, d.by), (Some(FormatId::GenericText), ConverterId::GenericText, "fallback"));
        let d = detect(Path::new("mail"), b"From: a@b\nTo: c@d\nSubject: hi\n\nbody");
        assert_eq!(d.format, Some(FormatId::Eml));
        let d = detect(Path::new("box"), b"From a@b Tue Mar 4 2031\nFrom: a@b\nSubject: x\n\nbody\n");
        assert_eq!(d.format, Some(FormatId::Mbox));
    }

    #[test]
    fn images_binaries_and_utf16_are_told_apart() {
        let d = detect(Path::new("scan.png"), b"\x89PNG\r\n\x1a\n0000");
        assert_eq!(d.skip.map(|s| s.0), Some(SkipReason::NoTextLayer));
        let d = detect(Path::new("prog"), b"\x7FELF\x02\x01\x01\0\0\0");
        assert_eq!(d.skip.map(|s| s.0), Some(SkipReason::Binary));
        let d = detect(Path::new("x.bin"), &[1, 0, 2, 0, 0, 0, 0, 0, 9, 9, 0, 0]);
        assert_eq!(d.skip.map(|s| s.0), Some(SkipReason::Binary));
        let utf16: Vec<u8> = "Memo: hello world".encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
        let d = detect(Path::new("memo.txt"), &utf16);
        assert_eq!((d.format, d.skip), (Some(FormatId::Text), None));
    }
}
