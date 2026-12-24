//! Jupyter notebooks (nbformat 4, and 3's worksheets): markdown cells
//! through the Markdown converter's block rules, code cells as code blocks
//! in the kernel's language, text outputs (stream, `text/plain`) as
//! paragraphs labelled `output`. Rich outputs (images, HTML) are not read.

use serde_json::Value;

use crate::convert::Ctx;
use crate::document::ElementKind;
use crate::emit::{CResult, ConvertError, Out};
use crate::outcome::Conversion;

fn source(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Array(a) => a.iter().filter_map(Value::as_str).collect(),
        _ => String::new(),
    }
}

fn markdown_cell(src: &str, out: &mut Out) -> CResult<()> {
    let src = crate::emit::clean(src);
    let src = src.trim();
    if src.is_empty() {
        return Ok(());
    }
    let base = out.begin()?;
    out.raw(src)?;
    for mut e in super::markdown::elements(src) {
        e.span = base + e.span.start..base + e.span.end;
        if let ElementKind::Heading { title, .. } = &mut e.kind {
            *title = base + title.start..base + title.end;
        }
        if let ElementKind::Table { header: Some(h) } = &mut e.kind {
            *h = base + h.start..base + h.end;
        }
        if let Some(parts) = &mut e.parts {
            for p in parts.iter_mut() {
                *p = base + p.start..base + p.end;
            }
        }
        out.element(e)?;
    }
    Ok(())
}

/// Converts a notebook.
pub fn convert(ctx: &Ctx, out: &mut Out) -> CResult<Conversion> {
    let mut conv = Conversion::default();
    let d = super::decode_text(ctx, &mut conv)?;
    conv.text_is_source = false;
    let nb: Value =
        serde_json::from_str(&d.text).map_err(|e| ConvertError::malformed(format!("notebook JSON: {e}")))?;
    let language = nb
        .pointer("/metadata/language_info/name")
        .or_else(|| nb.pointer("/metadata/kernelspec/language"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let mut cells: Vec<&Value> =
        nb.get("cells").and_then(Value::as_array).map(|a| a.iter().collect()).unwrap_or_default();
    if cells.is_empty() {
        if let Some(ws) = nb.get("worksheets").and_then(Value::as_array) {
            for w in ws {
                if let Some(a) = w.get("cells").and_then(Value::as_array) {
                    cells.extend(a.iter());
                }
            }
        }
    }
    if nb.get("cells").is_none() && nb.get("worksheets").is_none() {
        return Err(ConvertError::malformed("not a notebook: no cells"));
    }
    for cell in cells {
        let kind = cell.get("cell_type").and_then(Value::as_str).unwrap_or("");
        let src = source(cell.get("source").or_else(|| cell.get("input")).unwrap_or(&Value::Null));
        match kind {
            "markdown" | "heading" => markdown_cell(&src, out)?,
            "code" => {
                out.code(language.as_deref(), &src)?;
                for o in cell.get("outputs").and_then(Value::as_array).into_iter().flatten() {
                    let text = o
                        .get("text")
                        .map(source)
                        .or_else(|| o.pointer("/data/text~1plain").map(source))
                        .unwrap_or_default();
                    out.block_labelled(ElementKind::Paragraph, &text, Some("output"))?;
                }
            }
            _ => out.paragraph(&src)?,
        }
    }
    Ok(conv)
}
