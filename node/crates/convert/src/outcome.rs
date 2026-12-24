//! Typed outcomes of one conversion. Every file ends in exactly one, and each
//! maps onto a ledger state of RFC 0002 §5.3 (`indexed`, `skipped` with a
//! reason, `failed` with an error).

use serde::{Deserialize, Serialize};

use crate::registry::{ConverterId, FormatId};

/// Why a file was not converted, though nothing went wrong.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkipReason {
    /// No converter for this format (or a legacy variant this crate cannot
    /// read soundly).
    Unsupported,
    /// Password-protected or DRM-encrypted.
    Encrypted,
    /// Only images: a scan, a photo, an image-only PDF. OCR is a separate
    /// stage (RFC §5.2, decision 5).
    NoTextLayer,
    /// Over a size cap: the file, a decompressed member, or the converted
    /// text.
    TooLarge,
    /// Binary content that is not a known document format.
    Binary,
}

impl SkipReason {
    /// The ledger's reason string.
    pub fn as_str(self) -> &'static str {
        match self {
            SkipReason::Unsupported => "unsupported",
            SkipReason::Encrypted => "encrypted",
            SkipReason::NoTextLayer => "no_text_layer",
            SkipReason::TooLarge => "too_large",
            SkipReason::Binary => "binary",
        }
    }
}

/// What kind of failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureKind {
    /// The converter reported the file as malformed.
    Malformed,
    /// Reading the file failed.
    Io,
    /// The converter panicked (caught in the worker).
    Panic,
    /// The worker ran past the wall-clock timeout and was killed.
    Timeout,
    /// The worker went over its memory ceiling and was stopped.
    MemoryCeiling,
    /// The worker died without an outcome (signal, abort, stack overflow).
    Crashed,
    /// The worker's output broke the protocol.
    Protocol,
}

impl FailureKind {
    /// The ledger's error class string.
    pub fn as_str(self) -> &'static str {
        match self {
            FailureKind::Malformed => "malformed",
            FailureKind::Io => "io",
            FailureKind::Panic => "panic",
            FailureKind::Timeout => "timeout",
            FailureKind::MemoryCeiling => "memory_ceiling",
            FailureKind::Crashed => "crashed",
            FailureKind::Protocol => "protocol",
        }
    }
}

/// How sure the text decoder is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Confidence {
    /// The guess may be wrong; the text was decoded but is flagged.
    Low,
    /// Probably right.
    Medium,
    /// Strong statistical evidence.
    High,
    /// A byte-order mark, valid UTF-8 with non-ASCII, or pure ASCII.
    Certain,
}

/// The text encoding a converter found and used.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EncodingReport {
    /// WHATWG name (`UTF-8`, `UTF-16LE`, `windows-1252`, `KOI8-R`, ...) or
    /// `UTF-32LE` / `UTF-32BE`.
    pub name: String,
    /// How it was found: `bom`, `utf8`, `ascii`, `utf16-heuristic`,
    /// `detector`, `declared` (a charset in the file, e.g. RTF or e-mail).
    pub method: String,
    /// How sure.
    pub confidence: Confidence,
    /// Bytes that could not be decoded and became U+FFFD.
    pub replacements: u64,
}

/// What a successful conversion produced.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Conversion {
    /// Bytes of converted text sent.
    pub text_bytes: u64,
    /// Elements sent.
    pub elements: u64,
    /// The converted text is the file's own bytes (plain UTF-8 text and
    /// Markdown without a BOM): offsets can be read from the file (§3.4).
    pub text_is_source: bool,
    /// Text encoding, for text formats.
    pub encoding: Option<EncodingReport>,
    /// Pages, for paged formats.
    pub pages: Option<u32>,
    /// Pages that had images but no text (1-based), for PDFs with a text
    /// layer on some pages only.
    pub pages_without_text: Vec<u32>,
    /// Slides, for presentations.
    pub slides: Option<u32>,
    /// Sheets, for spreadsheets.
    pub sheets: Option<u32>,
    /// Things the owner may want to know: low-confidence decoding, parts
    /// skipped, attachments not read.
    pub warnings: Vec<String>,
}

/// The single result of converting one file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum Outcome {
    /// Converted text and elements were sent to the sink.
    Converted {
        /// The format detected.
        format: FormatId,
        /// The converter that ran.
        converter: ConverterId,
        /// Details.
        conversion: Conversion,
    },
    /// Not converted, by design.
    Skipped {
        /// The format detected, if any.
        format: Option<FormatId>,
        /// Why.
        reason: SkipReason,
        /// A human-readable detail.
        detail: String,
    },
    /// Conversion went wrong.
    Failed {
        /// The format detected, if any.
        format: Option<FormatId>,
        /// The class of failure.
        kind: FailureKind,
        /// The error.
        error: String,
    },
}

impl Outcome {
    /// The ledger state and reason: `("indexed", "")`, `("skipped",
    /// reason)` or `("failed", kind)`.
    pub fn ledger(&self) -> (&'static str, &'static str) {
        match self {
            Outcome::Converted { .. } => ("indexed", ""),
            Outcome::Skipped { reason, .. } => ("skipped", reason.as_str()),
            Outcome::Failed { kind, .. } => ("failed", kind.as_str()),
        }
    }

    /// Shorthand for a failure.
    pub fn failed(format: Option<FormatId>, kind: FailureKind, error: impl Into<String>) -> Self {
        Outcome::Failed { format, kind, error: error.into() }
    }

    /// Shorthand for a skip.
    pub fn skipped(format: Option<FormatId>, reason: SkipReason, detail: impl Into<String>) -> Self {
        Outcome::Skipped { format, reason, detail: detail.into() }
    }
}
