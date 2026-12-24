//! CSV and TSV for text search: table elements of rows (first row as the
//! header), split every [`ROWS_PER_TABLE`] rows so a big file is not one
//! element. Typed querying is the tabular vertical's.

use crate::convert::Ctx;
use crate::emit::{CResult, ConvertError, Out};
use crate::outcome::Conversion;

/// Rows per table element.
pub const ROWS_PER_TABLE: usize = 200;

fn delimiter(ext: &str, text: &str) -> u8 {
    if matches!(ext, "tsv" | "tab") {
        return b'\t';
    }
    let first = text.lines().next().unwrap_or("");
    let count = |c: char| first.matches(c).count();
    [(b',', count(',')), (b';', count(';')), (b'\t', count('\t')), (b'|', count('|'))]
        .into_iter()
        .max_by_key(|&(_, n)| n)
        .filter(|&(_, n)| n > 0)
        .map_or(b',', |(d, _)| d)
}

/// Converts a delimited file.
pub fn convert(ctx: &Ctx, out: &mut Out) -> CResult<Conversion> {
    let mut conv = Conversion::default();
    let d = super::decode_text(ctx, &mut conv)?;
    conv.text_is_source = false;
    let ext = ctx.path.extension().and_then(|e| e.to_str()).map(|e| e.to_ascii_lowercase()).unwrap_or_default();
    let mut rdr = csv::ReaderBuilder::new()
        .has_headers(false)
        .flexible(true)
        .delimiter(delimiter(&ext, &d.text))
        .from_reader(d.text.as_bytes());
    let mut header: Option<Vec<String>> = None;
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut bad = 0u64;
    for rec in rdr.records() {
        let rec = match rec {
            Ok(r) => r,
            Err(_) => {
                bad += 1;
                continue;
            }
        };
        let row: Vec<String> = rec.iter().map(str::to_string).collect();
        if row.iter().all(|c| c.trim().is_empty()) {
            continue;
        }
        if header.is_none() {
            header = Some(row);
            continue;
        }
        rows.push(row);
        if rows.len() == ROWS_PER_TABLE {
            flush(out, &header, &mut rows)?;
        }
    }
    if !rows.is_empty() || header.is_some() && out.elements() == 0 {
        flush(out, &header, &mut rows)?;
    }
    if bad > 0 {
        conv.warnings.push(format!("{bad} records could not be parsed"));
    }
    if header.is_none() && !d.text.trim().is_empty() {
        return Err(ConvertError::malformed("no records"));
    }
    Ok(conv)
}

fn flush(out: &mut Out, header: &Option<Vec<String>>, rows: &mut Vec<Vec<String>>) -> CResult<()> {
    let mut all = Vec::with_capacity(rows.len() + 1);
    if let Some(h) = header {
        all.push(h.clone());
    }
    all.append(rows);
    out.table(&all, header.is_some(), None)
}
