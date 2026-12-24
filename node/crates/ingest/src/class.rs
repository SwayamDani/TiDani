//! File classes: what kind of content a file holds, by extension. Admission
//! caps and chunk budgets are set per class.
//!
//! This is a stand-in for the format registry of RFC 0002 §5.2 (one table
//! in `shared/` that the node, the watcher, the docs and the UI all read).
//! When that registry exists, [`FileClass::from_path`] should read it.

use std::path::Path;

/// What kind of content a file holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum FileClass {
    /// Plain prose: `.txt`, `.rst`, `.tex`, `.org`, ...
    Prose,
    /// Markdown.
    Markdown,
    /// Source code.
    Code,
    /// Structured text data: CSV, TSV, JSON, YAML, TOML, XML, ...
    Data,
    /// Logs: large, append-only, line-oriented.
    Log,
    /// Formats that need a converter: PDF, Office, OpenDocument, EPUB, RTF,
    /// HTML, e-mail, notebooks.
    Document,
    /// Images (text only through OCR, which is not built).
    Image,
    /// Archives and other containers.
    Archive,
    /// Anything else. Indexed as generic text when the content sniffs as
    /// text (RFC §5.2), refused as binary otherwise.
    Unknown,
}

const CODE: &[&str] = &[
    "py", "pyi", "js", "mjs", "cjs", "jsx", "ts", "tsx", "go", "rs", "java", "kt", "kts", "scala", "c", "h", "cc",
    "cpp", "cxx", "hpp", "hh", "hxx", "cs", "rb", "php", "swift", "m", "mm", "lua", "pl", "pm", "r", "jl", "dart",
    "ex", "exs", "erl", "hs", "ml", "mli", "fs", "fsx", "clj", "sh", "bash", "zsh", "fish", "ps1", "sql", "vue",
    "svelte", "css", "scss", "less", "proto", "zig", "nim", "v", "sol", "gradle", "cmake", "mk",
];
const DATA: &[&str] = &[
    "csv",
    "tsv",
    "json",
    "jsonl",
    "ndjson",
    "yaml",
    "yml",
    "toml",
    "xml",
    "ini",
    "cfg",
    "conf",
    "properties",
    "parquet",
    "xlsx",
    "xls",
    "ods",
];
const DOCUMENT: &[&str] = &[
    "pdf", "docx", "doc", "pptx", "ppt", "odt", "odp", "rtf", "epub", "html", "htm", "xhtml", "eml", "msg", "mbox",
    "ipynb",
];
const IMAGE: &[&str] = &["png", "jpg", "jpeg", "gif", "bmp", "tif", "tiff", "webp", "heic", "svg", "ico"];
const ARCHIVE: &[&str] = &["zip", "tar", "gz", "tgz", "bz2", "xz", "zst", "7z", "rar", "jar", "whl"];
const PROSE: &[&str] = &["txt", "text", "rst", "tex", "org", "adoc", "asciidoc", "textile", "me"];
const MARKDOWN: &[&str] = &["md", "markdown", "mdown", "mkd", "mdx"];

impl FileClass {
    /// Class by extension (case-insensitive). Files without an extension
    /// that are conventionally prose (`README`, `LICENSE`, ...) are prose.
    pub fn from_path(path: &Path) -> FileClass {
        let ext = path.extension().and_then(|e| e.to_str()).map(|e| e.to_ascii_lowercase());
        let Some(ext) = ext else {
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            let upper = name.to_ascii_uppercase();
            return match upper.as_str() {
                "README" | "LICENSE" | "COPYING" | "NOTICE" | "AUTHORS" | "CHANGELOG" | "TODO" => FileClass::Prose,
                "MAKEFILE" | "DOCKERFILE" | "JUSTFILE" | "RAKEFILE" => FileClass::Code,
                _ => FileClass::Unknown,
            };
        };
        let e = ext.as_str();
        if MARKDOWN.contains(&e) {
            FileClass::Markdown
        } else if PROSE.contains(&e) {
            FileClass::Prose
        } else if CODE.contains(&e) {
            FileClass::Code
        } else if DATA.contains(&e) {
            FileClass::Data
        } else if e == "log" {
            FileClass::Log
        } else if DOCUMENT.contains(&e) {
            FileClass::Document
        } else if IMAGE.contains(&e) {
            FileClass::Image
        } else if ARCHIVE.contains(&e) {
            FileClass::Archive
        } else {
            FileClass::Unknown
        }
    }

    /// Whether a converter, not the plain-text path, reads this class. Such
    /// files are binary on disk by design, so admission does not apply its
    /// binary check to them.
    pub fn needs_converter(self) -> bool {
        matches!(self, FileClass::Document | FileClass::Image | FileClass::Archive)
    }

    /// Language name for code files, from the extension.
    pub fn code_language(path: &Path) -> Option<String> {
        let ext = path.extension()?.to_str()?.to_ascii_lowercase();
        let lang = match ext.as_str() {
            "py" | "pyi" => "python",
            "js" | "mjs" | "cjs" | "jsx" => "javascript",
            "ts" | "tsx" => "typescript",
            "rs" => "rust",
            "go" => "go",
            "java" => "java",
            "c" | "h" => "c",
            "cc" | "cpp" | "cxx" | "hpp" | "hh" | "hxx" => "cpp",
            "rb" => "ruby",
            "sh" | "bash" | "zsh" => "shell",
            other if CODE.contains(&other) => other,
            _ => return None,
        };
        Some(lang.to_string())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn classes() {
        assert_eq!(FileClass::from_path(Path::new("a/b.MD")), FileClass::Markdown);
        assert_eq!(FileClass::from_path(Path::new("x.rs")), FileClass::Code);
        assert_eq!(FileClass::from_path(Path::new("README")), FileClass::Prose);
        assert_eq!(FileClass::from_path(Path::new("x.zzq")), FileClass::Unknown);
        assert_eq!(FileClass::from_path(Path::new("x.pdf")), FileClass::Document);
        assert_eq!(FileClass::code_language(Path::new("a.tsx")).as_deref(), Some("typescript"));
    }
}
