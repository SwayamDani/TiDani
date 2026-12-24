//! The format registry (RFC 0002 §5.2): one table mapping extensions and
//! sniffed content to a format and its converter. The node, the watcher, the
//! docs and the desktop UI read the same table; [`export_json`] is the form
//! the UI and the docs take it in (`convert-worker registry` prints it).
//!
//! `class` mirrors `ingest::class::FileClass` (prose, markdown, code, data,
//! log, document, image, archive, unknown) so that module can read this
//! table at merge instead of keeping its own lists.

use serde::{Deserialize, Serialize};

/// A file format the node recognises.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FormatId {
    /// Plain prose text (`.txt`, `.rst`, `.tex`, ...).
    Text,
    /// A text file of no known format, indexed as text (recorded as such).
    GenericText,
    /// Markdown.
    Markdown,
    /// Source code (symbols come from the `code` crate).
    Code,
    /// Structured text data: JSON, YAML, TOML, XML, INI.
    Data,
    /// Log files.
    Log,
    /// Comma- or tab-separated values.
    Delimited,
    /// HTML and XHTML.
    Html,
    /// PDF.
    Pdf,
    /// Word 2007+ (`.docx`, `.docm`, `.dotx`).
    Docx,
    /// PowerPoint 2007+ (`.pptx`, `.pptm`, `.potx`, `.ppsx`).
    Pptx,
    /// Excel 2007+ (`.xlsx`, `.xlsm`).
    Xlsx,
    /// Excel binary workbook (`.xlsb`).
    Xlsb,
    /// Legacy Excel (`.xls`, BIFF).
    Xls,
    /// OpenDocument spreadsheet.
    Ods,
    /// OpenDocument text.
    Odt,
    /// OpenDocument presentation.
    Odp,
    /// Rich Text Format.
    Rtf,
    /// EPUB.
    Epub,
    /// One e-mail message (RFC 5322 / MIME).
    Eml,
    /// A mailbox of messages.
    Mbox,
    /// Outlook message (`.msg`, OLE compound file).
    Msg,
    /// Jupyter notebook.
    Ipynb,
    /// Legacy Word (`.doc`, OLE compound file).
    Doc,
    /// Legacy PowerPoint (`.ppt`, OLE compound file).
    Ppt,
    /// Raster or vector image.
    Image,
    /// An archive (zip, tar, 7z, ...).
    Archive,
    /// Apache Parquet.
    Parquet,
}

/// A converter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConverterId {
    /// Encoding detection and decoding; paragraphs and form-feed pages.
    Text,
    /// [`ConverterId::Text`] for files of unknown format.
    GenericText,
    /// Markdown via pulldown-cmark.
    Markdown,
    /// CSV/TSV as a table element stream.
    Delimited,
    /// HTML with main-content extraction.
    Html,
    /// PDF text layer with layout analysis.
    Pdf,
    /// docx.
    Docx,
    /// pptx.
    Pptx,
    /// xlsx, xlsb, xls, ods via calamine, as a sheet stream.
    Spreadsheet,
    /// OpenDocument text.
    Odt,
    /// OpenDocument presentation.
    Odp,
    /// RTF.
    Rtf,
    /// EPUB.
    Epub,
    /// One e-mail message.
    Email,
    /// mbox.
    Mbox,
    /// Outlook .msg.
    Msg,
    /// Jupyter notebook.
    Ipynb,
    /// Legacy Word text through the piece table.
    Doc,
    /// Legacy PowerPoint text atoms.
    Ppt,
    /// Images: recorded as "no text layer" for the OCR stage.
    Image,
    /// No converter: recorded as unsupported.
    None,
}

/// Which retrieval vertical a format feeds (RFC §8).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Vertical {
    /// Text retrieval.
    Text,
    /// Code retrieval (the `code` crate adds symbols).
    Code,
    /// Text retrieval of the cells, and the tabular vertical for queries.
    Tabular,
    /// None.
    None,
}

/// One format's entry.
#[derive(Debug, Clone, Serialize)]
pub struct FormatSpec {
    /// The format.
    pub id: FormatId,
    /// A display name.
    pub name: &'static str,
    /// Lower-case extensions without the dot.
    pub extensions: &'static [&'static str],
    /// The usual MIME type.
    pub mime: &'static str,
    /// `ingest::class::FileClass`, lower-case.
    pub class: &'static str,
    /// The vertical it feeds.
    pub vertical: Vertical,
    /// The converter.
    pub converter: ConverterId,
    /// How the content is recognised without an extension, if it is.
    pub sniff: &'static str,
}

/// One converter's entry.
#[derive(Debug, Clone, Serialize)]
pub struct ConverterSpec {
    /// The converter.
    pub id: ConverterId,
    /// Libraries it uses, with versions as pinned in Cargo.toml.
    pub libraries: &'static str,
    /// Their licences.
    pub licences: &'static str,
    /// What it extracts.
    pub extracts: &'static str,
    /// What it does not (known gaps).
    pub gaps: &'static str,
}

const CODE_EXT: &[&str] = &[
    "py", "pyi", "js", "mjs", "cjs", "jsx", "ts", "tsx", "go", "rs", "java", "kt", "kts", "scala", "c", "h", "cc",
    "cpp", "cxx", "hpp", "hh", "hxx", "cs", "rb", "php", "swift", "m", "mm", "lua", "pl", "pm", "r", "jl", "dart",
    "ex", "exs", "erl", "hs", "ml", "mli", "fs", "fsx", "clj", "sh", "bash", "zsh", "fish", "ps1", "sql", "vue",
    "svelte", "css", "scss", "less", "proto", "zig", "nim", "v", "sol", "gradle", "cmake", "mk",
];

/// Every format, in display order.
pub const FORMATS: &[FormatSpec] = &[
    FormatSpec {
        id: FormatId::Text,
        name: "Plain text",
        extensions: &["txt", "text", "rst", "tex", "org", "adoc", "asciidoc", "textile", "me"],
        mime: "text/plain",
        class: "prose",
        vertical: Vertical::Text,
        converter: ConverterId::Text,
        sniff: "text heuristic (no NUL outside UTF-16/32, decodable)",
    },
    FormatSpec {
        id: FormatId::Markdown,
        name: "Markdown",
        extensions: &["md", "markdown", "mdown", "mkd", "mdx"],
        mime: "text/markdown",
        class: "markdown",
        vertical: Vertical::Text,
        converter: ConverterId::Markdown,
        sniff: "extension only",
    },
    FormatSpec {
        id: FormatId::Code,
        name: "Source code",
        extensions: CODE_EXT,
        mime: "text/plain",
        class: "code",
        vertical: Vertical::Code,
        converter: ConverterId::Text,
        sniff: "extension only",
    },
    FormatSpec {
        id: FormatId::Data,
        name: "Structured text data",
        extensions: &["json", "jsonl", "ndjson", "yaml", "yml", "toml", "xml", "ini", "cfg", "conf", "properties"],
        mime: "text/plain",
        class: "data",
        vertical: Vertical::Text,
        converter: ConverterId::Text,
        sniff: "extension only",
    },
    FormatSpec {
        id: FormatId::Log,
        name: "Log",
        extensions: &["log"],
        mime: "text/plain",
        class: "log",
        vertical: Vertical::Text,
        converter: ConverterId::Text,
        sniff: "extension only",
    },
    FormatSpec {
        id: FormatId::Delimited,
        name: "CSV / TSV",
        extensions: &["csv", "tsv", "tab"],
        mime: "text/csv",
        class: "data",
        vertical: Vertical::Tabular,
        converter: ConverterId::Delimited,
        sniff: "extension only",
    },
    FormatSpec {
        id: FormatId::Html,
        name: "HTML",
        extensions: &["html", "htm", "xhtml", "shtml"],
        mime: "text/html",
        class: "document",
        vertical: Vertical::Text,
        converter: ConverterId::Html,
        sniff: "<!doctype html or <html near the start",
    },
    FormatSpec {
        id: FormatId::Pdf,
        name: "PDF",
        extensions: &["pdf"],
        mime: "application/pdf",
        class: "document",
        vertical: Vertical::Text,
        converter: ConverterId::Pdf,
        sniff: "%PDF- in the first 1024 bytes",
    },
    FormatSpec {
        id: FormatId::Docx,
        name: "Word (docx)",
        extensions: &["docx", "docm", "dotx", "dotm"],
        mime: "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        class: "document",
        vertical: Vertical::Text,
        converter: ConverterId::Docx,
        sniff: "zip with word/document.xml",
    },
    FormatSpec {
        id: FormatId::Pptx,
        name: "PowerPoint (pptx)",
        extensions: &["pptx", "pptm", "potx", "potm", "ppsx", "ppsm"],
        mime: "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        class: "document",
        vertical: Vertical::Text,
        converter: ConverterId::Pptx,
        sniff: "zip with ppt/presentation.xml",
    },
    FormatSpec {
        id: FormatId::Xlsx,
        name: "Excel (xlsx)",
        extensions: &["xlsx", "xlsm", "xltx", "xltm"],
        mime: "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        class: "data",
        vertical: Vertical::Tabular,
        converter: ConverterId::Spreadsheet,
        sniff: "zip with xl/workbook.xml",
    },
    FormatSpec {
        id: FormatId::Xlsb,
        name: "Excel binary (xlsb)",
        extensions: &["xlsb"],
        mime: "application/vnd.ms-excel.sheet.binary.macroEnabled.12",
        class: "data",
        vertical: Vertical::Tabular,
        converter: ConverterId::Spreadsheet,
        sniff: "zip with xl/workbook.bin",
    },
    FormatSpec {
        id: FormatId::Xls,
        name: "Excel 97-2003 (xls)",
        extensions: &["xls", "xlt"],
        mime: "application/vnd.ms-excel",
        class: "data",
        vertical: Vertical::Tabular,
        converter: ConverterId::Spreadsheet,
        sniff: "OLE compound file with a Workbook or Book stream",
    },
    FormatSpec {
        id: FormatId::Ods,
        name: "OpenDocument spreadsheet",
        extensions: &["ods", "ots"],
        mime: "application/vnd.oasis.opendocument.spreadsheet",
        class: "data",
        vertical: Vertical::Tabular,
        converter: ConverterId::Spreadsheet,
        sniff: "zip whose mimetype member names it",
    },
    FormatSpec {
        id: FormatId::Odt,
        name: "OpenDocument text",
        extensions: &["odt", "ott"],
        mime: "application/vnd.oasis.opendocument.text",
        class: "document",
        vertical: Vertical::Text,
        converter: ConverterId::Odt,
        sniff: "zip whose mimetype member names it",
    },
    FormatSpec {
        id: FormatId::Odp,
        name: "OpenDocument presentation",
        extensions: &["odp", "otp"],
        mime: "application/vnd.oasis.opendocument.presentation",
        class: "document",
        vertical: Vertical::Text,
        converter: ConverterId::Odp,
        sniff: "zip whose mimetype member names it",
    },
    FormatSpec {
        id: FormatId::Rtf,
        name: "Rich Text Format",
        extensions: &["rtf"],
        mime: "application/rtf",
        class: "document",
        vertical: Vertical::Text,
        converter: ConverterId::Rtf,
        sniff: "{\\rtf at the start",
    },
    FormatSpec {
        id: FormatId::Epub,
        name: "EPUB",
        extensions: &["epub"],
        mime: "application/epub+zip",
        class: "document",
        vertical: Vertical::Text,
        converter: ConverterId::Epub,
        sniff: "zip whose mimetype member is application/epub+zip",
    },
    FormatSpec {
        id: FormatId::Eml,
        name: "E-mail message",
        extensions: &["eml"],
        mime: "message/rfc822",
        class: "document",
        vertical: Vertical::Text,
        converter: ConverterId::Email,
        sniff: "RFC 5322 header lines at the start",
    },
    FormatSpec {
        id: FormatId::Mbox,
        name: "Mailbox",
        extensions: &["mbox", "mbx"],
        mime: "application/mbox",
        class: "document",
        vertical: Vertical::Text,
        converter: ConverterId::Mbox,
        sniff: "\"From \" separator line followed by headers",
    },
    FormatSpec {
        id: FormatId::Msg,
        name: "Outlook message",
        extensions: &["msg"],
        mime: "application/vnd.ms-outlook",
        class: "document",
        vertical: Vertical::Text,
        converter: ConverterId::Msg,
        sniff: "OLE compound file with __substg1.0_ streams",
    },
    FormatSpec {
        id: FormatId::Ipynb,
        name: "Jupyter notebook",
        extensions: &["ipynb"],
        mime: "application/x-ipynb+json",
        class: "document",
        vertical: Vertical::Text,
        converter: ConverterId::Ipynb,
        sniff: "JSON object with nbformat and cells",
    },
    FormatSpec {
        id: FormatId::Doc,
        name: "Word 97-2003 (doc)",
        extensions: &["doc", "dot"],
        mime: "application/msword",
        class: "document",
        vertical: Vertical::Text,
        converter: ConverterId::Doc,
        sniff: "OLE compound file with a WordDocument stream",
    },
    FormatSpec {
        id: FormatId::Ppt,
        name: "PowerPoint 97-2003 (ppt)",
        extensions: &["ppt", "pot", "pps"],
        mime: "application/vnd.ms-powerpoint",
        class: "document",
        vertical: Vertical::Text,
        converter: ConverterId::Ppt,
        sniff: "OLE compound file with a PowerPoint Document stream",
    },
    FormatSpec {
        id: FormatId::Image,
        name: "Image",
        extensions: &["png", "jpg", "jpeg", "gif", "bmp", "tif", "tiff", "webp", "heic", "heif", "ico"],
        mime: "image/*",
        class: "image",
        vertical: Vertical::None,
        converter: ConverterId::Image,
        sniff: "PNG, JPEG, GIF, BMP, TIFF, WebP, HEIF/AVIF magic",
    },
    FormatSpec {
        id: FormatId::Archive,
        name: "Archive",
        extensions: &["zip", "tar", "gz", "tgz", "bz2", "xz", "zst", "7z", "rar", "jar", "whl"],
        mime: "application/zip",
        class: "archive",
        vertical: Vertical::None,
        converter: ConverterId::None,
        sniff: "zip without a known document layout; gzip, xz, zstd, 7z, rar, tar magic",
    },
    FormatSpec {
        id: FormatId::Parquet,
        name: "Parquet",
        extensions: &["parquet"],
        mime: "application/vnd.apache.parquet",
        class: "data",
        vertical: Vertical::Tabular,
        converter: ConverterId::None,
        sniff: "PAR1 at the start",
    },
    FormatSpec {
        id: FormatId::GenericText,
        name: "Unknown text",
        extensions: &[],
        mime: "text/plain",
        class: "unknown",
        vertical: Vertical::Text,
        converter: ConverterId::GenericText,
        sniff: "any file that sniffs as text and matches nothing else",
    },
];

/// Every converter.
pub const CONVERTERS: &[ConverterSpec] = &[
    ConverterSpec { id: ConverterId::Text, libraries: "encoding_rs 0.8, chardetng 1.0", licences: "encoding_rs: (Apache-2.0 OR MIT) AND BSD-3-Clause; chardetng: Apache-2.0 OR MIT", extracts: "Decoded text (BOM, UTF-16/32 with or without BOM, UTF-8, legacy 8-bit and CJK encodings by detector), encoding and confidence; paragraphs at blank lines, form feeds as pages; code as code blocks", gaps: "Structure beyond paragraphs is left to ingest::document::text; detection on very short non-UTF-8 files is flagged low confidence rather than refused" },
    ConverterSpec { id: ConverterId::GenericText, libraries: "as text", licences: "as text", extracts: "As text; the ledger records that the format was unknown", gaps: "As text" },
    ConverterSpec { id: ConverterId::Markdown, libraries: "pulldown-cmark 0.13", licences: "MIT", extracts: "Headings, paragraphs, lists (items as parts), GFM tables (rows as parts, header), fenced code with language, footnotes, front matter; spans into the file's own bytes", gaps: "Nested lists are one item each at the top level" },
    ConverterSpec { id: ConverterId::Delimited, libraries: "csv 1.4", licences: "Unlicense OR MIT", extracts: "One table element, rows as parts, first row as header; delimiter by extension or sniffed", gaps: "For text search only; typed querying is the tabular vertical's" },
    ConverterSpec { id: ConverterId::Html, libraries: "html5ever 0.40 + markup5ever_rcdom 0.40", licences: "MIT OR Apache-2.0", extracts: "Main content (main/article, else body minus nav/header/footer/aside/forms), headings, paragraphs, lists, tables, pre/code; scripts, styles, templates dropped; charset from BOM, meta or detector", gaps: "No boilerplate scoring beyond the element rules; hidden-by-CSS text is kept" },
    ConverterSpec { id: ConverterId::Pdf, libraries: "pdf-extract 0.12 over lopdf 0.42", licences: "MIT, MIT", extracts: "Text layer per page with page numbers, reading order by recursive XY-cut (multi-column pages), repeated header/footer lines kept once as header/footer elements, aligned-gap tables as table elements, image-only pages reported, empty-password encryption opened", gaps: "Ruled tables without whitespace gaps, merged cells, rotated text, Type3 fonts without ToUnicode, and fonts pdf-extract cannot map come out wrong or missing; no OCR" },
    ConverterSpec { id: ConverterId::Docx, libraries: "zip 9 + quick-xml 0.42", licences: "MIT, MIT", extracts: "Body paragraphs, headings by style and outline level, lists, tables (rows as parts; a nested table's text once, inside its cell), content controls, text boxes (once, not the VML fallback), headers and footers (deduplicated), footnotes, endnotes, comments, tracked insertions (deletions dropped)", gaps: "Field codes show their result only; embedded objects and charts are not read; SmartArt text is not read" },
    ConverterSpec { id: ConverterId::Pptx, libraries: "zip 9 + quick-xml 0.42", licences: "MIT, MIT", extracts: "Per slide in presentation order: title as heading, text frames, grouped shapes, tables (rows as parts), chart titles, series names and categories, speaker notes, comments", gaps: "SmartArt and embedded objects not read; chart numeric values not read" },
    ConverterSpec { id: ConverterId::Spreadsheet, libraries: "calamine 0.38", licences: "MIT", extracts: "Per sheet: a sheet marker and table elements of non-empty rows (cells as text), split every 200 rows", gaps: "Text search only; formulas, merged-cell spans and charts are not read; querying is the tabular vertical's" },
    ConverterSpec { id: ConverterId::Odt, libraries: "zip 9 + quick-xml 0.42", licences: "MIT, MIT", extracts: "Headings with levels, paragraphs, lists, tables, footnotes and endnotes, annotations (comments), headers and footers of master pages", gaps: "Embedded objects and frames' images not read; encrypted files are skipped" },
    ConverterSpec { id: ConverterId::Odp, libraries: "zip 9 + quick-xml 0.42", licences: "MIT, MIT", extracts: "Per slide: title as heading, text boxes, tables, speaker notes", gaps: "Charts and embedded objects not read" },
    ConverterSpec { id: ConverterId::Rtf, libraries: "own parser + encoding_rs", licences: "-, (Apache-2.0 OR MIT) AND BSD-3-Clause", extracts: "Paragraphs, tables (\\cell/\\row), headers and footers, footnotes, annotations; \\ansicpg and \\'hh code pages, \\u escapes; fields as their result; tracked deletions, font tables, pictures and other destinations dropped", gaps: "Per-font charsets (\\fcharset) are not applied; shape text boxes (\\shptxt) are dropped; no heading levels" },
    ConverterSpec { id: ConverterId::Epub, libraries: "zip 9 + quick-xml 0.42 + the HTML converter", licences: "MIT, MIT", extracts: "Spine documents in reading order through the HTML converter", gaps: "DRM-encrypted books are skipped as encrypted; fixed-layout image books have no text" },
    ConverterSpec { id: ConverterId::Email, libraries: "mail-parser 0.11", licences: "Apache-2.0 OR MIT", extracts: "Subject as a heading, From/To/Cc/Date as a paragraph labelled headers, text body (HTML body through the HTML converter when there is no text part), attached .eml messages, attachment names", gaps: "Attachments other than messages are listed, not converted; encrypted (S/MIME, PGP) bodies are reported, not read" },
    ConverterSpec { id: ConverterId::Mbox, libraries: "mail-parser 0.11", licences: "Apache-2.0 OR MIT", extracts: "Each message as for e-mail, with a heading per message", gaps: "As e-mail" },
    ConverterSpec { id: ConverterId::Msg, libraries: "cfb 0.16, chrono 0.4", licences: "MIT; MIT OR Apache-2.0", extracts: "Subject, sender, recipients, date, plain-text body (UTF-16 or 8-bit property streams), attachment names", gaps: "Compressed-RTF-only bodies are not read; attachments are listed, not converted; tested on synthetic files only (no Outlook-made fixture)" },
    ConverterSpec { id: ConverterId::Ipynb, libraries: "serde_json 1", licences: "MIT OR Apache-2.0", extracts: "Markdown cells through the Markdown converter's rules (as paragraphs and headings), code cells as code blocks with the kernel language, text outputs", gaps: "Rich outputs (images, HTML) not read" },
    ConverterSpec { id: ConverterId::Doc, libraries: "cfb 0.16 + own piece-table reader", licences: "MIT", extracts: "Text through the piece table (8-bit and UTF-16 pieces): paragraphs, table rows, text boxes; headers and footers (PlcfHdd stories), footnotes, endnotes and comments as their own elements; field results without field codes; tracked deletions dropped", gaps: "No styles (no headings or lists); a multi-paragraph first cell of a row is split; Word 6/95 files and encrypted files are skipped" },
    ConverterSpec { id: ConverterId::Ppt, libraries: "cfb 0.16 + own record walker", licences: "MIT", extracts: "Per slide in slide-list order: placeholder text (title as heading) and the text boxes of the slide's drawing (through the persist directory), speaker notes matched by slide id", gaps: "Tables come out as one paragraph per cell; charts and embedded objects not read; encrypted files are skipped" },
    ConverterSpec { id: ConverterId::Image, libraries: "none", licences: "-", extracts: "Nothing: recorded as no text layer for the OCR stage", gaps: "No OCR (RFC decision 5)" },
    ConverterSpec { id: ConverterId::None, libraries: "none", licences: "-", extracts: "Nothing: recorded as unsupported", gaps: "Archives are not expanded; Parquet belongs to the tabular vertical" },
];

/// The entry for a format.
pub fn format(id: FormatId) -> &'static FormatSpec {
    FORMATS.iter().find(|f| f.id == id).unwrap_or(&FORMATS[FORMATS.len() - 1])
}

/// The entry for a converter.
pub fn converter(id: ConverterId) -> &'static ConverterSpec {
    CONVERTERS.iter().find(|c| c.id == id).unwrap_or(&CONVERTERS[CONVERTERS.len() - 1])
}

/// The format registered for a lower-case extension.
pub fn by_extension(ext: &str) -> Option<&'static FormatSpec> {
    let ext = ext.to_ascii_lowercase();
    FORMATS.iter().find(|f| f.extensions.contains(&ext.as_str()))
}

/// The code language for an extension (for code blocks' metadata).
pub fn code_language(ext: &str) -> Option<&'static str> {
    Some(match ext.to_ascii_lowercase().as_str() {
        "py" | "pyi" => "python",
        "js" | "mjs" | "cjs" | "jsx" => "javascript",
        "ts" | "tsx" => "typescript",
        "go" => "go",
        "rs" => "rust",
        "java" => "java",
        "kt" | "kts" => "kotlin",
        "scala" => "scala",
        "c" | "h" => "c",
        "cc" | "cpp" | "cxx" | "hpp" | "hh" | "hxx" => "cpp",
        "cs" => "csharp",
        "rb" => "ruby",
        "php" => "php",
        "swift" => "swift",
        "m" | "mm" => "objective-c",
        "lua" => "lua",
        "pl" | "pm" => "perl",
        "r" => "r",
        "jl" => "julia",
        "dart" => "dart",
        "ex" | "exs" => "elixir",
        "erl" => "erlang",
        "hs" => "haskell",
        "ml" | "mli" => "ocaml",
        "fs" | "fsx" => "fsharp",
        "clj" => "clojure",
        "sh" | "bash" | "zsh" | "fish" => "shell",
        "ps1" => "powershell",
        "sql" => "sql",
        "vue" => "vue",
        "svelte" => "svelte",
        "css" | "scss" | "less" => "css",
        "proto" => "protobuf",
        "zig" => "zig",
        "nim" => "nim",
        "v" => "v",
        "sol" => "solidity",
        "gradle" => "groovy",
        "cmake" => "cmake",
        "mk" => "make",
        _ => return None,
    })
}

/// The registry as the UI and docs take it.
#[derive(Debug, Serialize)]
pub struct Export {
    /// Schema version of this export.
    pub version: u32,
    /// Formats.
    pub formats: &'static [FormatSpec],
    /// Converters.
    pub converters: &'static [ConverterSpec],
}

/// The registry as JSON.
pub fn export_json() -> String {
    serde_json::to_string_pretty(&Export { version: 1, formats: FORMATS, converters: CONVERTERS }).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn extensions_are_unique_and_every_converter_is_described() {
        let mut seen = HashSet::new();
        for f in FORMATS {
            for e in f.extensions {
                assert!(seen.insert(*e), "extension {e} registered twice");
                assert_eq!(*e, e.to_ascii_lowercase());
            }
            assert!(CONVERTERS.iter().any(|c| c.id == f.converter), "{:?}", f.id);
        }
        for c in CONVERTERS {
            assert!(!c.extracts.is_empty() && !c.gaps.is_empty());
        }
    }

    #[test]
    fn export_round_trips_as_json() {
        let v: serde_json::Value = serde_json::from_str(&export_json()).unwrap_or_default();
        assert_eq!(v["formats"].as_array().map(|a| a.len()), Some(FORMATS.len()));
        assert_eq!(v["formats"][0]["id"], "text");
    }
}
