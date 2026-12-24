//! Pass 1 over a file: every sheet's tables located and their columns typed.

use crate::error::Result;
use crate::infer::InferOptions;
use crate::layout::{LayoutOptions, SheetLayout, SheetScanner};
use crate::read::{Flow, Merge, ReadNotes, SheetInfo, Source};

/// One sheet after pass 1.
#[derive(Debug, Clone)]
pub struct SheetPlan {
    /// The sheet.
    pub info: SheetInfo,
    /// Its tables, notes and warnings.
    pub layout: SheetLayout,
    /// Column groups chosen from the first window (pass 2 needs the same).
    pub groups: Vec<(u32, Option<u32>)>,
    /// Merged cells (pass 2 fills them the same way).
    pub merges: Vec<Merge>,
}

/// A whole file after pass 1.
#[derive(Debug, Clone)]
pub struct FilePlan {
    /// Sheets in workbook order (sheets without cells are left out).
    pub sheets: Vec<SheetPlan>,
    /// What the reader noted (encoding, delimiter, cut cells).
    pub notes: ReadNotes,
}

/// Scan every sheet of `src` and locate its tables.
pub fn plan(src: &mut dyn Source, layout: &LayoutOptions, infer: &InferOptions) -> Result<FilePlan> {
    let mut sheets = Vec::new();
    let infos: Vec<SheetInfo> = src.sheets().to_vec();
    for info in infos {
        if info.no_cells {
            continue;
        }
        let merges = src.merges(info.index)?;
        let mut scanner = SheetScanner::new(*layout, *infer, merges.clone());
        src.scan(info.index, &mut |row| {
            scanner.push(row);
            Ok(Flow::Continue)
        })?;
        let (layout, groups) = scanner.finish();
        sheets.push(SheetPlan { info, layout, groups, merges });
    }
    Ok(FilePlan { sheets, notes: src.notes() })
}
