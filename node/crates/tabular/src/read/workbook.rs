//! Workbooks through calamine. xlsx and xlsm are streamed cell by cell
//! (the shared-strings table is the only whole-file structure in memory);
//! xls, xlsb and ods have no streaming reader in calamine, so a sheet is
//! loaded whole and the caller refuses such files above a size ceiling.

use std::fs::File;
use std::io::{BufReader, Cursor, Read, Seek};
use std::path::Path;
use std::sync::Arc;

use calamine::{
    open_workbook_auto, open_workbook_from_rs, Data, DataRef, ExcelDateTime, Reader, SheetType, SheetVisible, Sheets,
};

use super::{Cell, Flow, Format, Merge, ReadLimits, ReadNotes, Row, SheetInfo, Source};
use crate::error::{Error, Result};

/// A workbook as a source of sheets: read from its file, or from a snapshot of its bytes.
pub struct WorkbookSource<RS = BufReader<File>> {
    book: Sheets<RS>,
    sheets: Vec<SheetInfo>,
    limits: ReadLimits,
    notes: ReadNotes,
}

fn excel_datetime(dt: &ExcelDateTime) -> Cell {
    if dt.is_duration() {
        return Cell::Text(format!("{}", dt.as_f64()));
    }
    let (y, m, d, h, mi, s, ms) = dt.to_ymd_hms_milli();
    if !crate::lex::valid_ymd(y as i32, m as u32, d as u32) {
        return Cell::Number(dt.as_f64());
    }
    let days = crate::lex::days_from_civil(y as i32, m as u32, d as u32);
    let micros = ((h as i64 * 60 + mi as i64) * 60 + s as i64) * 1_000_000 + ms as i64 * 1000;
    Cell::DateTime { days, micros }
}

fn from_ref(v: &DataRef<'_>) -> Cell {
    match v {
        DataRef::Int(i) => Cell::Number(*i as f64),
        DataRef::Float(f) => Cell::Number(*f),
        DataRef::String(s) => text(s),
        DataRef::SharedString(s) => text(s),
        DataRef::Bool(b) => Cell::Bool(*b),
        DataRef::DateTime(dt) => excel_datetime(dt),
        DataRef::DateTimeIso(s) | DataRef::DurationIso(s) => text(s),
        DataRef::Error(e) => Cell::Error(format!("{e}")),
        DataRef::Empty => Cell::Empty,
    }
}

fn from_data(v: &Data) -> Cell {
    match v {
        Data::Int(i) => Cell::Number(*i as f64),
        Data::Float(f) => Cell::Number(*f),
        Data::String(s) => text(s),
        Data::Bool(b) => Cell::Bool(*b),
        Data::DateTime(dt) => excel_datetime(dt),
        Data::DateTimeIso(s) | Data::DurationIso(s) => text(s),
        Data::Error(e) => Cell::Error(format!("{e}")),
        Data::Empty => Cell::Empty,
    }
}

fn text(s: &str) -> Cell {
    if s.trim().is_empty() {
        Cell::Empty
    } else {
        Cell::Text(s.to_string())
    }
}

impl WorkbookSource {
    /// Open `path`; `format` only labels errors (calamine detects the container itself).
    pub fn open(path: &Path, format: Format, limits: ReadLimits) -> Result<Self> {
        let book = open_workbook_auto(path).map_err(|e| Error::Read(format!("{format:?} workbook: {e}")))?;
        Ok(Self::from_book(book, limits))
    }
}

/// The in-memory form.
pub type BytesWorkbook = WorkbookSource<Cursor<Arc<[u8]>>>;

impl BytesWorkbook {
    /// Read `bytes`, a snapshot of the file at `path` (whose extension picks the reader, as for a file).
    pub fn from_bytes(path: &Path, bytes: Arc<[u8]>, format: Format, limits: ReadLimits) -> Result<Self> {
        let err = |e: String| Error::Read(format!("{format:?} workbook: {e}"));
        let c = Cursor::new(bytes);
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
        let book = match ext.as_str() {
            "xls" => Sheets::Xls(open_workbook_from_rs(c).map_err(|e: calamine::XlsError| err(e.to_string()))?),
            "xlsx" | "xlsm" => {
                Sheets::Xlsx(open_workbook_from_rs(c).map_err(|e: calamine::XlsxError| err(e.to_string()))?)
            }
            "xlsb" => Sheets::Xlsb(open_workbook_from_rs(c).map_err(|e: calamine::XlsbError| err(e.to_string()))?),
            "ods" => Sheets::Ods(open_workbook_from_rs(c).map_err(|e: calamine::OdsError| err(e.to_string()))?),
            _ => calamine::open_workbook_auto_from_rs(c).map_err(|e| err(e.to_string()))?,
        };
        Ok(Self::from_book(book, limits))
    }
}

impl<RS: Read + Seek> WorkbookSource<RS> {
    fn from_book(book: Sheets<RS>, limits: ReadLimits) -> Self {
        let sheets = book
            .sheets_metadata()
            .iter()
            .enumerate()
            .map(|(index, s)| SheetInfo {
                name: s.name.clone(),
                index,
                hidden: s.visible != SheetVisible::Visible,
                no_cells: !matches!(s.typ, SheetType::WorkSheet),
            })
            .collect();
        WorkbookSource { book, sheets, limits, notes: ReadNotes::default() }
    }

    fn note(&mut self, w: String) {
        if !self.notes.warnings.contains(&w) {
            self.notes.warnings.push(w);
        }
    }
}

/// Collects cells arriving in row-major order into rows.
struct RowBuilder {
    number: u32,
    cells: Vec<Cell>,
    max_columns: usize,
    max_cell_bytes: usize,
    cut_cols: bool,
    cut_cells: bool,
    out_of_order: bool,
    stopped: bool,
}

impl RowBuilder {
    fn push(&mut self, row0: u32, col0: u32, cell: Cell, f: &mut dyn FnMut(Row) -> Result<Flow>) -> Result<Flow> {
        let number = row0 + 1;
        let mut flow = Flow::Continue;
        if number != self.number {
            if number < self.number {
                self.out_of_order = true;
                return Ok(Flow::Stop);
            }
            flow = self.flush(f)?;
            self.number = number;
            if flow == Flow::Stop {
                self.stopped = true;
                return Ok(flow);
            }
        }
        let col = col0 as usize;
        if col >= self.max_columns {
            self.cut_cols |= !cell.is_empty();
            return Ok(flow);
        }
        let cell = match cell {
            Cell::Text(mut s) if s.len() > self.max_cell_bytes => {
                let mut end = self.max_cell_bytes;
                while !s.is_char_boundary(end) {
                    end -= 1;
                }
                s.truncate(end);
                self.cut_cells = true;
                Cell::Text(s)
            }
            c => c,
        };
        if cell.is_empty() {
            return Ok(flow);
        }
        if self.cells.len() <= col {
            self.cells.resize(col + 1, Cell::Empty);
        }
        self.cells[col] = cell;
        Ok(flow)
    }

    fn flush(&mut self, f: &mut dyn FnMut(Row) -> Result<Flow>) -> Result<Flow> {
        if self.cells.is_empty() || self.number == 0 {
            self.cells.clear();
            return Ok(Flow::Continue);
        }
        let cells = std::mem::take(&mut self.cells);
        f(Row { number: self.number, cells })
    }
}

impl<RS: Read + Seek> Source for WorkbookSource<RS> {
    fn sheets(&self) -> &[SheetInfo] {
        &self.sheets
    }

    fn merges(&mut self, sheet: usize) -> Result<Vec<Merge>> {
        let name = self.sheets.get(sheet).map(|s| s.name.clone()).ok_or_else(|| Error::Read("no such sheet".into()))?;
        let dims = match &mut self.book {
            Sheets::Xlsx(x) => x.merge_cells_by_sheet_name(&name).unwrap_or_default(),
            Sheets::Xls(x) => x.merge_cells_by_sheet_name(&name).unwrap_or_default(),
            _ => Vec::new(),
        };
        Ok(dims
            .into_iter()
            .map(|d| Merge { first_row: d.start.0, first_col: d.start.1, last_row: d.end.0, last_col: d.end.1 })
            .collect())
    }

    fn scan(&mut self, sheet: usize, f: &mut dyn FnMut(Row) -> Result<Flow>) -> Result<()> {
        let info = self.sheets.get(sheet).cloned().ok_or_else(|| Error::Read("no such sheet".into()))?;
        if info.no_cells {
            return Ok(());
        }
        let mut b = RowBuilder {
            number: 0,
            cells: Vec::new(),
            max_columns: self.limits.max_columns,
            max_cell_bytes: self.limits.max_cell_bytes,
            cut_cols: false,
            cut_cells: false,
            out_of_order: false,
            stopped: false,
        };
        match &mut self.book {
            Sheets::Xlsx(x) => {
                let mut cells = x.worksheet_cells_reader(&info.name).map_err(|e| Error::Read(e.to_string()))?;
                while let Some(cell) = cells.next_cell().map_err(|e| Error::Read(e.to_string()))? {
                    let (r, c) = cell.get_position();
                    if b.push(r, c, from_ref(cell.get_value()), f)? == Flow::Stop {
                        break;
                    }
                }
            }
            other => {
                let range = other.worksheet_range(&info.name).map_err(|e| Error::Read(e.to_string()))?;
                let (r0, c0) = range.start().unwrap_or((0, 0));
                'rows: for (i, row) in range.rows().enumerate() {
                    for (j, v) in row.iter().enumerate() {
                        if b.push(r0 + i as u32, c0 + j as u32, from_data(v), f)? == Flow::Stop {
                            break 'rows;
                        }
                    }
                }
            }
        }
        if !b.out_of_order && !b.stopped {
            b.flush(f)?;
        }
        if b.out_of_order {
            return Err(Error::Read(format!("sheet '{}' stores its rows out of order; not supported", info.name)));
        }
        if b.cut_cols {
            self.note(format!("sheet '{}': columns past {} were dropped", info.name, self.limits.max_columns));
        }
        if b.cut_cells {
            self.note(format!(
                "sheet '{}': cells longer than {} bytes were cut",
                info.name, self.limits.max_cell_bytes
            ));
        }
        Ok(())
    }

    fn notes(&self) -> ReadNotes {
        self.notes.clone()
    }
}
