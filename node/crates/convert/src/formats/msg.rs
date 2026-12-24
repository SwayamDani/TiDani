//! Outlook `.msg` ([MS-OXMSG]): an OLE compound file of MAPI property
//! streams. Read: subject, sender, display To/Cc, submit time, the
//! plain-text body (`PR_BODY`, UTF-16 or 8-bit), the HTML body through the
//! HTML converter when there is no plain one, and attachment names. Not
//! read: compressed-RTF-only bodies (`PR_RTF_COMPRESSED`), attachment
//! contents, embedded messages' bodies.

use std::io::{Cursor, Read};

use crate::convert::Ctx;
use crate::emit::{CResult, ConvertError, Out};
use crate::outcome::Conversion;

type Cfb<'a> = cfb::CompoundFile<Cursor<&'a [u8]>>;

fn read_stream(c: &mut Cfb, path: &str, max: u64) -> Option<Vec<u8>> {
    let mut s = c.open_stream(path).ok()?;
    let mut buf = Vec::new();
    s.by_ref().take(max).read_to_end(&mut buf).ok()?;
    Some(buf)
}

/// A string property under `dir` (`""` for the message), UTF-16 (001F) or
/// 8-bit (001E).
fn string_prop(c: &mut Cfb, dir: &str, id: u16, max: u64) -> Option<String> {
    if let Some(b) = read_stream(c, &format!("{dir}/__substg1.0_{id:04X}001F"), max) {
        let units: Vec<u16> = b.as_chunks::<2>().0.iter().map(|p| u16::from_le_bytes([p[0], p[1]])).collect();
        let s = String::from_utf16_lossy(&units);
        return Some(s.trim_end_matches('\0').to_string());
    }
    if let Some(b) = read_stream(c, &format!("{dir}/__substg1.0_{id:04X}001E"), max) {
        let d = crate::textenc::decode(&b);
        return Some(d.text.trim_end_matches('\0').to_string());
    }
    None
}

/// PR_CLIENT_SUBMIT_TIME (0x0039) or PR_MESSAGE_DELIVERY_TIME (0x0E06)
/// from the fixed-size property stream, as `YYYY-MM-DD HH:MM:SS` UTC.
fn submit_time(c: &mut Cfb) -> Option<String> {
    let b = read_stream(c, "/__properties_version1.0", 1 << 20)?;
    let entries = b.get(32..)?;
    for e in entries.as_chunks::<16>().0 {
        let tag = u32::from_le_bytes([e[0], e[1], e[2], e[3]]);
        let (id, ty) = ((tag >> 16) as u16, (tag & 0xFFFF) as u16);
        if ty == 0x0040 && (id == 0x0039 || id == 0x0E06) {
            let ft = u64::from_le_bytes([e[8], e[9], e[10], e[11], e[12], e[13], e[14], e[15]]);
            let secs = (ft / 10_000_000).checked_sub(11_644_473_600)? as i64;
            let dt = chrono::DateTime::from_timestamp(secs, 0)?;
            return Some(dt.format("%Y-%m-%d %H:%M:%S UTC").to_string());
        }
    }
    None
}

/// Converts a .msg.
pub fn convert(ctx: &Ctx, out: &mut Out) -> CResult<Conversion> {
    let mut c = cfb::CompoundFile::open(Cursor::new(ctx.bytes))
        .map_err(|e| ConvertError::malformed(format!("OLE container: {e}")))?;
    let max = ctx.opts.max_member_bytes;
    let mut conv = Conversion::default();
    let class = string_prop(&mut c, "", 0x001A, 4096).unwrap_or_default();
    if class.to_ascii_uppercase().contains("SMIME") {
        conv.warnings.push("S/MIME message: encrypted or signed body may not be read".into());
    }
    if let Some(s) = string_prop(&mut c, "", 0x0037, max) {
        out.heading(1, &s)?;
    }
    let mut meta = Vec::new();
    let name = string_prop(&mut c, "", 0x0C1A, 4096);
    let addr = string_prop(&mut c, "", 0x0C1F, 4096).or_else(|| string_prop(&mut c, "", 0x5D01, 4096));
    match (name, addr) {
        (Some(n), Some(a)) if !a.is_empty() && n != a => meta.push(format!("From: {n} <{a}>")),
        (Some(n), _) => meta.push(format!("From: {n}")),
        (None, Some(a)) => meta.push(format!("From: {a}")),
        _ => {}
    }
    for (k, id) in [("To", 0x0E04u16), ("Cc", 0x0E03)] {
        if let Some(v) = string_prop(&mut c, "", id, 1 << 16).filter(|v| !v.trim().is_empty()) {
            meta.push(format!("{k}: {v}"));
        }
    }
    if let Some(t) = submit_time(&mut c) {
        meta.push(format!("Date: {t}"));
    }
    out.block_labelled(crate::document::ElementKind::Paragraph, &meta.join("\n"), Some("headers"))?;
    let body = string_prop(&mut c, "", 0x1000, max);
    match body {
        Some(b) if !b.trim().is_empty() => {
            for p in b.replace("\r\n", "\n").split("\n\n") {
                out.paragraph(p)?;
            }
        }
        _ => {
            let html = read_stream(&mut c, "/__substg1.0_10130102", max)
                .map(|b| super::html::decode_html(&b, &mut Conversion::default()))
                .or_else(|| string_prop(&mut c, "", 0x1013, max));
            match html {
                Some(h) => super::html::emit_html(&h, out, true)?,
                None => {
                    if c.exists("/__substg1.0_10090102") {
                        conv.warnings.push("body is compressed RTF only: not read".into());
                    }
                }
            }
        }
    }
    let attach_dirs: Vec<String> = c
        .read_root_storage()
        .filter(|e| e.is_storage() && e.name().starts_with("__attach_version1.0_"))
        .map(|e| format!("/{}", e.name()))
        .collect();
    let mut names = Vec::new();
    for d in attach_dirs {
        let n = string_prop(&mut c, &d, 0x3707, 4096)
            .or_else(|| string_prop(&mut c, &d, 0x3704, 4096))
            .or_else(|| string_prop(&mut c, &d, 0x3001, 4096))
            .unwrap_or_else(|| "(unnamed)".into());
        names.push(n);
    }
    if !names.is_empty() {
        out.paragraph(&format!("Attachments: {}", names.join(", ")))?;
        conv.warnings.push(format!("{} attachment(s) listed, not converted", names.len()));
    }
    if out.elements() == 0 {
        return Err(ConvertError::malformed("no message properties found"));
    }
    Ok(conv)
}
