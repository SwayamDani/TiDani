//! E-mail (eml) and mailboxes (mbox) through mail-parser, which decodes
//! MIME, transfer encodings and charsets. Per message: the subject as a
//! heading, From/To/Cc/Date as a paragraph labelled `headers`, the plain
//! text bodies (an HTML body through the HTML converter when there is no
//! plain one), attached messages recursively (depth 4), and the names of
//! other attachments, which are not converted. Encrypted (S/MIME, PGP)
//! bodies are reported in the warnings, not read.

use std::io::Cursor;

use mail_parser::{Address, Message, MessageParser, MimeHeaders};

use crate::convert::Ctx;
use crate::emit::{CResult, ConvertError, Out};
use crate::outcome::Conversion;

const MAX_NESTING: usize = 4;

fn addresses(a: Option<&Address>) -> Option<String> {
    let a = a?;
    let list: Vec<String> = a
        .iter()
        .map(|x| match (x.name(), x.address()) {
            (Some(n), Some(e)) => format!("{n} <{e}>"),
            (Some(n), None) => n.to_string(),
            (None, Some(e)) => e.to_string(),
            (None, None) => String::new(),
        })
        .filter(|s| !s.is_empty())
        .collect();
    (!list.is_empty()).then(|| list.join(", "))
}

fn paragraphs(text: &str, out: &mut Out) -> CResult<()> {
    for p in text.replace("\r\n", "\n").split("\n\n") {
        out.paragraph(p)?;
    }
    Ok(())
}

fn message(m: &Message, out: &mut Out, conv: &mut Conversion, depth: usize, level: u8) -> CResult<()> {
    if let Some(s) = m.subject() {
        out.heading(level, s)?;
    }
    let mut meta = Vec::new();
    for (k, v) in [("From", addresses(m.from())), ("To", addresses(m.to())), ("Cc", addresses(m.cc()))] {
        if let Some(v) = v {
            meta.push(format!("{k}: {v}"));
        }
    }
    if let Some(d) = m.date() {
        meta.push(format!("Date: {}", d.to_rfc3339()));
    }
    out.block_labelled(crate::document::ElementKind::Paragraph, &meta.join("\n"), Some("headers"))?;

    let root = m.root_part();
    if let Some(ct) = root.content_type() {
        let full = format!("{}/{}", ct.ctype(), ct.subtype().unwrap_or("")).to_ascii_lowercase();
        if full == "multipart/encrypted" || full == "application/pkcs7-mime" || full == "application/x-pkcs7-mime" {
            conv.warnings.push(format!("message {:?}: encrypted body not read", m.subject().unwrap_or("")));
        }
    }
    let mut had_text = false;
    for i in 0..m.text_body_count() {
        if let Some(p) = m.text_part(i as u32) {
            if p.is_text_html() {
                continue;
            }
            if let Some(t) = p.text_contents() {
                paragraphs(t, out)?;
                had_text = true;
            }
        }
    }
    if !had_text {
        for i in 0..m.html_body_count() {
            if let Some(t) = m.html_part(i as u32).and_then(|p| p.text_contents()) {
                super::html::emit_html(t, out, true)?;
            }
        }
    }
    let mut names = Vec::new();
    for a in m.attachments() {
        if let Some(inner) = a.message() {
            if depth < MAX_NESTING {
                message(inner, out, conv, depth + 1, (level + 1).min(6))?;
            }
            continue;
        }
        names.push(a.attachment_name().unwrap_or("(unnamed)").to_string());
    }
    if !names.is_empty() {
        out.paragraph(&format!("Attachments: {}", names.join(", ")))?;
        conv.warnings.push(format!("{} attachment(s) listed, not converted", names.len()));
    }
    Ok(())
}

/// Converts one message.
pub fn convert_eml(ctx: &Ctx, out: &mut Out) -> CResult<Conversion> {
    let m = MessageParser::default()
        .parse(ctx.bytes)
        .ok_or_else(|| ConvertError::malformed("not a parseable e-mail message"))?;
    let mut conv = Conversion::default();
    message(&m, out, &mut conv, 0, 1)?;
    Ok(conv)
}

/// Converts a mailbox.
pub fn convert_mbox(ctx: &Ctx, out: &mut Out) -> CResult<Conversion> {
    let mut conv = Conversion::default();
    let parser = MessageParser::default();
    let mut n = 0;
    let mut bad = 0;
    for item in mail_parser::mailbox::mbox::MessageIterator::new(Cursor::new(ctx.bytes)) {
        let Ok(raw) = item else {
            bad += 1;
            continue;
        };
        match parser.parse(raw.contents()) {
            Some(m) => {
                message(&m, out, &mut conv, 0, 1)?;
                n += 1;
            }
            None => bad += 1,
        }
    }
    if n == 0 {
        return Err(ConvertError::malformed("no messages in mailbox"));
    }
    if bad > 0 {
        conv.warnings.push(format!("{bad} message(s) could not be parsed"));
    }
    Ok(conv)
}
