//! One module per converter, plus helpers they share.

pub mod delimited;
pub mod doc;
pub mod docx;
pub mod epub;
pub mod html;
pub mod ipynb;
pub mod mail;
pub mod markdown;
pub mod msg;
pub mod odf;
pub mod pdf;
pub mod ppt;
pub mod pptx;
pub mod rtf;
pub mod sheet;
pub mod text;
pub(crate) mod xml;
pub(crate) mod zipx;

use crate::convert::Ctx;
use crate::emit::{CResult, ConvertError};
use crate::outcome::{Confidence, Conversion, SkipReason};
use crate::textenc::{self, Decoded};

/// Decodes a text file, refusing binary content, and records the encoding
/// (with a warning when confidence is low) in `conv`.
pub(crate) fn decode_text(ctx: &Ctx, conv: &mut Conversion) -> CResult<Decoded> {
    if textenc::looks_binary(ctx.bytes) {
        return Err(ConvertError::Skip(SkipReason::Binary, "binary content".into()));
    }
    let d = textenc::decode(ctx.bytes);
    note_encoding(&d, conv);
    Ok(d)
}

/// Records a decoding in `conv`.
pub(crate) fn note_encoding(d: &Decoded, conv: &mut Conversion) {
    if d.report.confidence == Confidence::Low {
        conv.warnings.push(format!(
            "encoding guessed as {} with low confidence ({} replacement characters); text may be mis-decoded",
            d.report.name, d.report.replacements
        ));
    }
    conv.text_is_source = d.identical;
    conv.encoding = Some(d.report.clone());
}
