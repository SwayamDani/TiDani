//! What a listed Drive file becomes on the node: whether it is exported at all, and the
//! relative path (`<file_id>/<name><ext>`) its converted text is indexed under.
//!
//! Names come from the owner's Drive and are untrusted: they are sanitised so a name can never
//! leave its directory, and the id (the only other path component) is validated to a strict
//! alphabet before it is used.

use crate::api::SyncedFile;

const MAX_NAME_CHARS: usize = 120;
const NATIVE_PREFIX: &str = "application/vnd.google-apps.";

/// Whether `id` is usable as a path component: `^[A-Za-z0-9_-]{1,200}$`.
pub fn valid_file_id(id: &str) -> bool {
    (1..=200).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// A name safe as one path component: `<>:"/\|?*` and control characters become `_`, leading and
/// trailing spaces and dots go, at most 120 characters, and an empty result is `fallback`.
pub fn sanitise_name(name: &str, fallback: &str) -> String {
    let replaced: String =
        name.chars().map(|c| if c.is_control() || "<>:\"/\\|?*".contains(c) { '_' } else { c }).collect();
    let trimmed = replaced.trim_matches(|c| c == ' ' || c == '.');
    let capped: String = trimmed.chars().take(MAX_NAME_CHARS).collect();
    let capped = capped.trim_matches(|c| c == ' ' || c == '.');
    if capped.is_empty() {
        fallback.to_string()
    } else {
        capped.to_string()
    }
}

/// What to do with one listed file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Plan {
    /// Export it and index it at `rel`.
    Export {
        /// `<file_id>/<name><ext>`.
        rel: String,
    },
    /// Do not export; the ledger gets `skipped` with this reason at `rel`.
    Skip {
        /// `<file_id>/<name>` (no extension).
        rel: String,
        /// The ledger reason.
        reason: &'static str,
    },
}

impl Plan {
    /// The relative path.
    pub fn rel(&self) -> &str {
        match self {
            Plan::Export { rel } | Plan::Skip { rel, .. } => rel,
        }
    }
}

/// The extension a MIME type stands for, for files whose name has none.
fn ext_for_mime(mime: &str) -> Option<&'static str> {
    Some(match mime {
        "application/pdf" => "pdf",
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document" => "docx",
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet" => "xlsx",
        "application/vnd.openxmlformats-officedocument.presentationml.presentation" => "pptx",
        "application/msword" => "doc",
        "application/vnd.ms-excel" => "xls",
        "application/vnd.ms-powerpoint" => "ppt",
        "application/vnd.oasis.opendocument.text" => "odt",
        "application/vnd.oasis.opendocument.spreadsheet" => "ods",
        "application/vnd.oasis.opendocument.presentation" => "odp",
        "application/rtf" | "text/rtf" => "rtf",
        "text/plain" => "txt",
        "text/csv" => "csv",
        "text/tab-separated-values" => "tsv",
        "text/markdown" | "text/x-markdown" => "md",
        "text/html" => "html",
        "application/json" => "json",
        "application/xml" | "text/xml" => "xml",
        "application/epub+zip" => "epub",
        _ => return None,
    })
}

/// Splits `name` at its last dot into (stem, lower-cased extension) when the extension is 1-8
/// ASCII alphanumerics and the stem is not empty.
fn split_ext(name: &str) -> Option<(&str, String)> {
    let (stem, ext) = name.rsplit_once('.')?;
    let ok = (1..=8).contains(&ext.len()) && ext.bytes().all(|b| b.is_ascii_alphanumeric());
    (ok && !stem.trim_matches(|c| c == ' ' || c == '.').is_empty()).then(|| (stem, ext.to_ascii_lowercase()))
}

/// The plan for one listed file; `None` when its id cannot be used in a path (the entry is
/// ignored).
pub fn plan(file: &SyncedFile) -> Option<Plan> {
    if !valid_file_id(&file.id) {
        return None;
    }
    let id = file.id.as_str();
    let name = file.name.as_deref().unwrap_or("");
    let mime = file.mime_type.as_deref().map(|m| m.split(';').next().unwrap_or("").trim().to_ascii_lowercase());
    let mime = mime.as_deref().unwrap_or("");
    if let Some(kind) = mime.strip_prefix(NATIVE_PREFIX) {
        let ext = match kind {
            "document" | "presentation" => "txt",
            "spreadsheet" => "csv",
            _ => {
                return Some(Plan::Skip {
                    rel: format!("{id}/{}", sanitise_name(name, id)),
                    reason: "unsupported_google_type",
                })
            }
        };
        // The base drops a short trailing ".ext" of the name, as the Python cache did.
        let stem = split_ext(name).map_or(name, |(s, _)| s);
        return Some(Plan::Export { rel: format!("{id}/{}.{ext}", sanitise_name(stem, id)) });
    }
    if let Some((stem, ext)) = split_ext(name) {
        return Some(Plan::Export { rel: format!("{id}/{}.{ext}", sanitise_name(stem, id)) });
    }
    match ext_for_mime(mime) {
        Some(ext) => Some(Plan::Export { rel: format!("{id}/{}.{ext}", sanitise_name(name, id)) }),
        None => Some(Plan::Skip { rel: format!("{id}/{}", sanitise_name(name, id)), reason: "unknown_type" }),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
    use super::*;

    fn file(id: &str, name: Option<&str>, mime: Option<&str>) -> SyncedFile {
        SyncedFile {
            id: id.into(),
            name: name.map(Into::into),
            mime_type: mime.map(Into::into),
            modified_time: None,
            trashed: false,
        }
    }

    #[test]
    fn ids() {
        for ok in ["a", "A-b_9", &"x".repeat(200)] {
            assert!(valid_file_id(ok), "{ok}");
        }
        for bad in ["", "a/b", "..", "a b", "a\0", "é", &"x".repeat(201), "a.b"] {
            assert!(!valid_file_id(bad), "{bad:?}");
        }
    }

    #[test]
    fn hostile_names_stay_one_component() {
        for name in
            ["../x", "a/b", "..", ".", "a\\b", "x\0y", "  ..  ", "CON:", "a\nb", "\u{202e}evil", "/etc/passwd", "~"]
        {
            let s = sanitise_name(name, "ID");
            assert!(
                !s.contains('/') && !s.contains('\\') && !s.contains('\0') && !s.contains(".."),
                "{name:?} -> {s:?}"
            );
            assert!(!s.is_empty());
            assert_eq!(std::path::Path::new(&s).components().count(), 1, "{s:?}");
        }
        assert_eq!(sanitise_name("..", "ID"), "ID");
        assert_eq!(sanitise_name("../x", "ID"), "_x");
        assert_eq!(sanitise_name("a/b", "ID"), "a_b");
        assert_eq!(sanitise_name("x\0y", "ID"), "x_y");
        assert_eq!(sanitise_name(" . name . ", "ID"), "name");
    }

    #[test]
    fn long_and_unicode_names_cap_on_a_char_boundary() {
        let long = "é".repeat(500);
        let s = sanitise_name(&long, "ID");
        assert_eq!(s.chars().count(), 120);
        assert!(s.chars().all(|c| c == 'é'));
        assert_eq!(sanitise_name("日本語のファイル", "ID"), "日本語のファイル");
        let padded = format!("{} .", "a".repeat(119));
        assert_eq!(sanitise_name(&padded, "ID"), "a".repeat(119));
    }

    #[test]
    fn natives() {
        let doc = plan(&file("d1", Some("Plan: Q3/4"), Some("application/vnd.google-apps.document"))).unwrap();
        assert_eq!(doc, Plan::Export { rel: "d1/Plan_ Q3_4.txt".into() });
        let sheet = plan(&file("s1", Some("Budget.xlsx"), Some("application/vnd.google-apps.spreadsheet"))).unwrap();
        assert_eq!(sheet.rel(), "s1/Budget.csv");
        let slides = plan(&file("p1", None, Some("application/vnd.google-apps.presentation"))).unwrap();
        assert_eq!(slides.rel(), "p1/p1.txt");
        let folder = plan(&file("f1", Some("Dir"), Some("application/vnd.google-apps.folder"))).unwrap();
        assert_eq!(folder, Plan::Skip { rel: "f1/Dir".into(), reason: "unsupported_google_type" });
        for kind in ["form", "drawing", "shortcut", "site", "map", "script", "jam", "unknown-new"] {
            let p = plan(&file("g", Some("n"), Some(&format!("application/vnd.google-apps.{kind}")))).unwrap();
            assert!(matches!(p, Plan::Skip { reason: "unsupported_google_type", .. }), "{kind}");
        }
    }

    #[test]
    fn binaries() {
        let p = plan(&file("b1", Some("Report.PDF"), Some("application/pdf"))).unwrap();
        assert_eq!(p.rel(), "b1/Report.pdf");
        let p = plan(&file("b2", Some("scan"), Some("application/pdf"))).unwrap();
        assert_eq!(p.rel(), "b2/scan.pdf");
        let docx = "application/vnd.openxmlformats-officedocument.wordprocessingml.document";
        let p = plan(&file("b3", Some("memo"), Some(docx))).unwrap();
        assert_eq!(p.rel(), "b3/memo.docx");
        // The name's own extension wins over the MIME type.
        let p = plan(&file("b4", Some("notes.md"), Some("text/plain"))).unwrap();
        assert_eq!(p.rel(), "b4/notes.md");
        let p = plan(&file("b5", Some("blob"), Some("application/x-weird"))).unwrap();
        assert_eq!(p, Plan::Skip { rel: "b5/blob".into(), reason: "unknown_type" });
        let p = plan(&file("b6", None, None)).unwrap();
        assert_eq!(p, Plan::Skip { rel: "b6/b6".into(), reason: "unknown_type" });
        let p = plan(&file("b7", Some("a.csv; x"), Some("text/csv; charset=utf-8"))).unwrap();
        assert_eq!(p.rel(), "b7/a.csv; x.csv");
    }

    #[test]
    fn bad_ids_are_ignored_and_traversal_never_reaches_a_path() {
        assert!(plan(&file("../x", Some("n"), Some("application/pdf"))).is_none());
        assert!(plan(&file("", Some("n"), Some("application/pdf"))).is_none());
        let p = plan(&file("ok", Some("../../etc/passwd.txt"), Some("text/plain"))).unwrap();
        assert!(p.rel().starts_with("ok/") && !p.rel()[3..].contains('/'), "{}", p.rel());
    }
}
