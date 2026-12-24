//! Spreadsheets (xlsx, xlsm, xlsb, xls, ods) through calamine, as a sheet
//! element stream for text search: per sheet a sheet marker, then table
//! elements of its non-empty rows (cells as display text), split every
//! [`ROWS_PER_TABLE`] rows. Querying is the tabular vertical's.

use std::io::Cursor;
use std::sync::Arc;

use calamine::{Data, Reader};

use crate::convert::Ctx;
use crate::document::{ElementKind, Unit};
use crate::emit::{CResult, ConvertError, Out};
use crate::outcome::Conversion;

/// Rows per table element.
pub const ROWS_PER_TABLE: usize = 200;

fn cell(d: &Data) -> String {
    match d {
        Data::Empty => String::new(),
        Data::DateTime(dt) => match dt.as_datetime() {
            Some(t) => {
                let s = t.format("%Y-%m-%d %H:%M:%S").to_string();
                s.strip_suffix(" 00:00:00").map(str::to_string).unwrap_or(s)
            }
            None => dt.as_f64().to_string(),
        },
        Data::Error(e) => format!("#{e:?}"),
        other => other.to_string(),
    }
}

fn map_err(e: calamine::Error) -> ConvertError {
    let m = e.to_string();
    if m.to_ascii_lowercase().contains("password") || m.to_ascii_lowercase().contains("encrypt") {
        ConvertError::encrypted(m)
    } else {
        ConvertError::malformed(format!("spreadsheet: {m}"))
    }
}

/// Converts a workbook.
pub fn convert(ctx: &Ctx, out: &mut Out) -> CResult<Conversion> {
    let mut wb = calamine::open_workbook_auto_from_rs(Cursor::new(ctx.bytes)).map_err(map_err)?;
    let mut conv = Conversion::default();
    let names = wb.sheet_names().to_vec();
    let mut sheets = 0u32;
    for name in names {
        let range = match wb.worksheet_range(&name) {
            Ok(r) => r,
            Err(e) => {
                let e = map_err(e);
                if matches!(e, ConvertError::Skip(..)) {
                    return Err(e);
                }
                conv.warnings.push(format!("sheet {name}: {e}"));
                continue;
            }
        };
        sheets += 1;
        let unit: Arc<str> = Arc::from(name.as_str());
        out.marker(ElementKind::Sheet, Some(Unit::Sheet(unit)), Some(&name))?;
        let mut rows: Vec<Vec<String>> = Vec::new();
        for r in range.rows() {
            let mut cells: Vec<String> = r.iter().map(cell).collect();
            while cells.last().is_some_and(|c| c.trim().is_empty()) {
                cells.pop();
            }
            if cells.iter().all(|c| c.trim().is_empty()) {
                continue;
            }
            rows.push(cells);
            if rows.len() == ROWS_PER_TABLE {
                out.table(&std::mem::take(&mut rows), false, Some(&name))?;
            }
        }
        if !rows.is_empty() {
            out.table(&rows, false, Some(&name))?;
        }
    }
    out.set_unit(None);
    conv.sheets = Some(sheets);
    Ok(conv)
}
