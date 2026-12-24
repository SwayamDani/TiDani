//! In-process conversion: detect, check limits, run one converter, map its
//! result to an [`Outcome`]. Panics are caught here so a converter bug is a
//! `failed` outcome, not a dead caller; but a hang, a runaway allocation or
//! a stack overflow can only be contained by the worker process
//! ([`crate::isolate`]), which is how the node runs this.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::emit::{ConvertError, Out, Sink, SinkError};
use crate::formats;
use crate::outcome::{Conversion, FailureKind, Outcome, SkipReason};
use crate::registry::{ConverterId, FormatId};
use crate::sniff::{self, Detection};

/// Limits for one conversion.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Options {
    /// Files larger than this are skipped as too large.
    pub max_file_bytes: u64,
    /// Converted text larger than this stops the conversion (too large).
    pub max_text_bytes: u64,
    /// A zip member (or other decompressed part) larger than this is
    /// refused: the zip-bomb guard.
    pub max_member_bytes: u64,
}

impl Default for Options {
    fn default() -> Self {
        Options { max_file_bytes: 256 << 20, max_text_bytes: 64 << 20, max_member_bytes: 256 << 20 }
    }
}

/// What a converter sees.
pub struct Ctx<'a> {
    /// The file's path (for the extension and messages only).
    pub path: &'a Path,
    /// The file's bytes.
    pub bytes: &'a [u8],
    /// Limits.
    pub opts: &'a Options,
    /// Detection result.
    pub detection: &'a Detection,
}

/// Reads and converts a file.
pub fn convert_file(path: &Path, opts: &Options, sink: &mut dyn Sink) -> Outcome {
    let meta = match std::fs::metadata(path) {
        Ok(m) => m,
        Err(e) => return Outcome::failed(None, FailureKind::Io, format!("{}: {e}", path.display())),
    };
    if meta.len() > opts.max_file_bytes {
        return Outcome::skipped(
            None,
            SkipReason::TooLarge,
            format!("{} bytes, over the {}-byte cap", meta.len(), opts.max_file_bytes),
        );
    }
    match std::fs::read(path) {
        Ok(bytes) => convert_bytes(path, &bytes, opts, sink),
        // `read` reserves the file size up front; under the worker's heap
        // ceiling that fails cleanly instead of aborting.
        Err(e) if e.kind() == std::io::ErrorKind::OutOfMemory => Outcome::failed(
            None,
            FailureKind::MemoryCeiling,
            format!("{}: reading {} bytes would exceed the heap ceiling", path.display(), meta.len()),
        ),
        Err(e) => Outcome::failed(None, FailureKind::Io, format!("{}: {e}", path.display())),
    }
}

/// Converts bytes; `path` gives the extension.
pub fn convert_bytes(path: &Path, bytes: &[u8], opts: &Options, sink: &mut dyn Sink) -> Outcome {
    if bytes.len() as u64 > opts.max_file_bytes {
        return Outcome::skipped(None, SkipReason::TooLarge, format!("{} bytes, over the cap", bytes.len()));
    }
    let detection = match catch_unwind(|| sniff::detect(path, bytes)) {
        Ok(d) => d,
        Err(p) => {
            return Outcome::failed(None, FailureKind::Panic, format!("detection panicked: {}", panic_message(&p)))
        }
    };
    if let Some((reason, detail)) = &detection.skip {
        return Outcome::skipped(detection.format, *reason, detail.clone());
    }
    let format = detection.format.unwrap_or(FormatId::GenericText);
    let ctx = Ctx { path, bytes, opts, detection: &detection };
    let mut out = Out::new(sink, opts.max_text_bytes);
    let result = catch_unwind(AssertUnwindSafe(|| run(&ctx, &mut out)));
    let (text_bytes, elements) = (out.pos() as u64, out.elements());
    match result {
        Ok(Ok(mut conversion)) => {
            conversion.text_bytes = text_bytes;
            conversion.elements = elements;
            if let Some(n) = &detection.note {
                conversion.warnings.insert(0, n.clone());
            }
            if detection.converter == ConverterId::GenericText {
                conversion.warnings.insert(0, "unknown format: indexed as generic text".into());
            }
            Outcome::Converted { format, converter: detection.converter, conversion }
        }
        Ok(Err(e)) => error_outcome(Some(format), e),
        Err(p) => {
            Outcome::failed(Some(format), FailureKind::Panic, format!("converter panicked: {}", panic_message(&p)))
        }
    }
}

/// Maps a converter error to an outcome.
pub fn error_outcome(format: Option<FormatId>, e: ConvertError) -> Outcome {
    match e {
        ConvertError::Sink(SinkError::TooLarge(n)) => {
            Outcome::skipped(format, SkipReason::TooLarge, format!("converted text over {n} bytes"))
        }
        ConvertError::Sink(SinkError::Closed(m)) => Outcome::failed(format, FailureKind::Io, m),
        ConvertError::Skip(r, m) => Outcome::skipped(format, r, m),
        ConvertError::Malformed(m) => Outcome::failed(format, FailureKind::Malformed, m),
        ConvertError::Io(e) => Outcome::failed(format, FailureKind::Io, e.to_string()),
    }
}

/// The text of a caught panic.
pub fn panic_message(p: &Box<dyn std::any::Any + Send>) -> String {
    if let Some(s) = p.downcast_ref::<&str>() {
        s.to_string()
    } else if let Some(s) = p.downcast_ref::<String>() {
        s.clone()
    } else {
        "unknown panic".into()
    }
}

fn run(ctx: &Ctx, out: &mut Out) -> Result<Conversion, ConvertError> {
    match ctx.detection.converter {
        ConverterId::Text | ConverterId::GenericText => formats::text::convert(ctx, out),
        ConverterId::Markdown => formats::markdown::convert(ctx, out),
        ConverterId::Delimited => formats::delimited::convert(ctx, out),
        ConverterId::Html => formats::html::convert(ctx, out),
        ConverterId::Pdf => formats::pdf::convert(ctx, out),
        ConverterId::Docx => formats::docx::convert(ctx, out),
        ConverterId::Pptx => formats::pptx::convert(ctx, out),
        ConverterId::Spreadsheet => formats::sheet::convert(ctx, out),
        ConverterId::Odt => formats::odf::convert_odt(ctx, out),
        ConverterId::Odp => formats::odf::convert_odp(ctx, out),
        ConverterId::Rtf => formats::rtf::convert(ctx, out),
        ConverterId::Epub => formats::epub::convert(ctx, out),
        ConverterId::Email => formats::mail::convert_eml(ctx, out),
        ConverterId::Mbox => formats::mail::convert_mbox(ctx, out),
        ConverterId::Msg => formats::msg::convert(ctx, out),
        ConverterId::Ipynb => formats::ipynb::convert(ctx, out),
        ConverterId::Doc => formats::doc::convert(ctx, out),
        ConverterId::Ppt => formats::ppt::convert(ctx, out),
        ConverterId::Image => Err(ConvertError::Skip(SkipReason::NoTextLayer, "image".into())),
        ConverterId::None => Err(ConvertError::unsupported("no converter")),
    }
}
