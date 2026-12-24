//! Zip containers (OOXML, ODF, EPUB): bounded member reads, encrypted-member
//! detection, OOXML relationships.

use std::collections::HashMap;
use std::io::{Cursor, Read};

use zip::result::ZipError;
use zip::ZipArchive;

use crate::emit::{CResult, ConvertError};

/// An opened container.
pub struct Container<'a> {
    zip: ZipArchive<Cursor<&'a [u8]>>,
    max_member: u64,
}

fn zip_error(e: ZipError) -> ConvertError {
    match e {
        ZipError::UnsupportedArchive(m) if m.to_ascii_lowercase().contains("password") => {
            ConvertError::encrypted("password-protected zip member")
        }
        ZipError::Io(e) => ConvertError::malformed(format!("zip: {e}")),
        e => ConvertError::malformed(format!("zip: {e}")),
    }
}

impl<'a> Container<'a> {
    /// Opens a zip.
    pub fn open(bytes: &'a [u8], max_member: u64) -> CResult<Self> {
        let zip = ZipArchive::new(Cursor::new(bytes)).map_err(zip_error)?;
        Ok(Container { zip, max_member })
    }

    /// Member names.
    pub fn names(&self) -> Vec<String> {
        self.zip.file_names().flatten().map(|n| n.into_owned()).collect()
    }

    fn resolve(&self, name: &str) -> Option<String> {
        let name = name.trim_start_matches('/');
        if self.zip.index_for_name(name).is_some() {
            return Some(name.to_string());
        }
        self.zip.file_names().flatten().find(|n| n.eq_ignore_ascii_case(name)).map(|n| n.into_owned())
    }

    /// Whether a member exists.
    pub fn has(&self, name: &str) -> bool {
        self.resolve(name).is_some()
    }

    /// Reads a member, or `None` if absent. Encrypted members are a skip,
    /// members over the cap are a too-large skip.
    pub fn read(&mut self, name: &str) -> CResult<Option<Vec<u8>>> {
        let Some(name) = self.resolve(name) else {
            return Ok(None);
        };
        let max = self.max_member;
        let mut f = match self.zip.by_name(&name) {
            Ok(f) => f,
            Err(e) => return Err(zip_error(e)),
        };
        if f.encrypted() {
            return Err(ConvertError::encrypted(format!("encrypted zip member {name}")));
        }
        if f.size() > max {
            return Err(ConvertError::too_large(format!("member {name} expands to {} bytes", f.size())));
        }
        let mut buf = Vec::with_capacity(f.size().min(max) as usize);
        // The declared size can lie; the read is bounded either way.
        f.by_ref()
            .take(max + 1)
            .read_to_end(&mut buf)
            .map_err(|e| ConvertError::malformed(format!("zip member {name}: {e}")))?;
        if buf.len() as u64 > max {
            return Err(ConvertError::too_large(format!("member {name} expands past {max} bytes")));
        }
        Ok(Some(buf))
    }

    /// Reads a member that must exist.
    pub fn read_required(&mut self, name: &str) -> CResult<Vec<u8>> {
        self.read(name)?.ok_or_else(|| ConvertError::malformed(format!("missing {name}")))
    }
}

/// Joins a relationship target to the directory of the part that owns it.
pub fn join(base_part: &str, target: &str) -> String {
    if let Some(abs) = target.strip_prefix('/') {
        return abs.to_string();
    }
    let mut parts: Vec<&str> = base_part.split('/').collect();
    parts.pop();
    for seg in target.split('/') {
        match seg {
            ".." => {
                parts.pop();
            }
            "." | "" => {}
            s => parts.push(s),
        }
    }
    parts.join("/")
}

/// A relationship.
#[derive(Debug, Clone)]
pub struct Rel {
    /// Type URI's last segment (`header`, `footer`, `slide`, `notesSlide`, ...).
    pub kind: String,
    /// Resolved part name.
    pub target: String,
    /// External (a URL), not a part.
    pub external: bool,
}

/// Reads `part`'s relationships, by id.
pub fn rels(c: &mut Container, part: &str) -> CResult<HashMap<String, Rel>> {
    let (dir, file) = part.rsplit_once('/').unwrap_or(("", part));
    let rels_name = if dir.is_empty() { format!("_rels/{file}.rels") } else { format!("{dir}/_rels/{file}.rels") };
    let mut map = HashMap::new();
    let Some(bytes) = c.read(&rels_name)? else {
        return Ok(map);
    };
    let root = super::xml::parse(&bytes)?;
    let mut all = Vec::new();
    root.find_all("Relationship", &mut all);
    for r in all {
        let (Some(id), Some(target)) = (r.attr("Id"), r.attr("Target")) else { continue };
        let kind = r.attr("Type").unwrap_or("").rsplit('/').next().unwrap_or("").to_string();
        let external = r.attr("TargetMode") == Some("External");
        let target = if external { target.to_string() } else { join(part, target) };
        map.insert(id.to_string(), Rel { kind, target, external });
    }
    Ok(map)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn joins_targets() {
        assert_eq!(join("ppt/slides/slide1.xml", "../notesSlides/notesSlide1.xml"), "ppt/notesSlides/notesSlide1.xml");
        assert_eq!(join("word/document.xml", "header1.xml"), "word/header1.xml");
        assert_eq!(join("word/document.xml", "/word/footer.xml"), "word/footer.xml");
    }
}
