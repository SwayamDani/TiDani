//! EPUB 2 and 3: the OPF spine in reading order, each content document
//! through the HTML converter (whole body, navigation dropped). The EPUB 3
//! navigation document is not repeated. Books whose content documents are
//! encrypted (DRM) are skipped as encrypted; font obfuscation is not DRM
//! and is ignored.

use std::collections::HashMap;

use crate::convert::Ctx;
use crate::emit::{CResult, ConvertError, Out};
use crate::outcome::Conversion;

use super::xml;
use super::zipx::{join, Container};

/// Decodes `%XX` escapes in an href.
fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Some(v) = std::str::from_utf8(&b[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Converts an EPUB.
pub fn convert(ctx: &Ctx, out: &mut Out) -> CResult<Conversion> {
    let mut c = Container::open(ctx.bytes, ctx.opts.max_member_bytes)?;
    let container = xml::parse(&c.read_required("META-INF/container.xml")?)?;
    let opf_path = container
        .find("rootfile")
        .and_then(|r| r.attr("full-path"))
        .map(str::to_string)
        .ok_or_else(|| ConvertError::malformed("EPUB without a rootfile"))?;
    let opf = xml::parse(&c.read_required(&opf_path)?)?;
    let mut items: HashMap<String, (String, String, String)> = HashMap::new(); // id -> (path, media, properties)
    let mut all = Vec::new();
    opf.find_all("item", &mut all);
    for it in all {
        if let (Some(id), Some(href)) = (it.attr("id"), it.attr("href")) {
            let path = join(&opf_path, &percent_decode(href.split('#').next().unwrap_or(href)));
            items.insert(
                id.to_string(),
                (
                    path,
                    it.attr("media-type").unwrap_or("").to_string(),
                    it.attr("properties").unwrap_or("").to_string(),
                ),
            );
        }
    }
    if let Some(enc) = c.read("META-INF/encryption.xml")? {
        let root = xml::parse(&enc)?;
        let mut datas = Vec::new();
        root.find_all("EncryptedData", &mut datas);
        for d in datas {
            let alg = d.find("EncryptionMethod").and_then(|m| m.attr("Algorithm")).unwrap_or("");
            let font_obfuscation = alg.contains("idpf.org/2008/embedding") || alg.contains("ns.adobe.com/pdf/enc");
            let uri = d.find("CipherReference").and_then(|r| r.attr("URI")).unwrap_or("");
            let is_content = items
                .values()
                .any(|(p, m, _)| p.ends_with(&percent_decode(uri)) && (m.contains("html") || m.contains("xml")));
            if !font_obfuscation && is_content {
                return Err(ConvertError::encrypted("EPUB content documents are encrypted (DRM)"));
            }
        }
    }
    let mut conv = Conversion::default();
    let mut refs = Vec::new();
    opf.find_all("itemref", &mut refs);
    let mut docs = 0;
    for r in refs {
        let Some((path, media, props)) = r.attr("idref").and_then(|id| items.get(id)).cloned() else { continue };
        if props.split_whitespace().any(|p| p == "nav") || !(media.contains("html") || media.is_empty()) {
            continue;
        }
        let Some(bytes) = c.read(&path)? else {
            conv.warnings.push(format!("spine document {path} missing"));
            continue;
        };
        let mut tmp = Conversion::default();
        let text = super::html::decode_html(&bytes, &mut tmp);
        super::html::emit_html(&text, out, false)?;
        docs += 1;
    }
    if docs == 0 {
        conv.warnings.push("no readable spine documents".into());
    }
    Ok(conv)
}
