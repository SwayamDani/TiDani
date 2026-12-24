//! Readers: every format is turned into rows of [`Cell`]s, streamed to a
//! callback one row at a time so no reader holds a whole sheet unless its
//! format leaves no choice (xls, ods; see [`workbook`]).

pub mod text;
pub mod workbook;

use std::path::Path;

use crate::error::{Error, Result};

/// One cell as the file holds it.
#[derive(Debug, Clone, PartialEq)]
pub enum Cell {
    /// Nothing in the cell.
    Empty,
    /// Text: everything from a delimited file, and text cells of a workbook.
    Text(String),
    /// A workbook number.
    Number(f64),
    /// A workbook boolean.
    Bool(bool),
    /// A workbook date or date-time: days since 1970-01-01 and microseconds into the day.
    DateTime {
        /// Days since 1970-01-01.
        days: i32,
        /// Microseconds since midnight.
        micros: i64,
    },
    /// A workbook error value (`#DIV/0!`).
    Error(String),
}

impl Cell {
    /// True when the cell holds nothing (whitespace-only text counts as nothing).
    pub fn is_empty(&self) -> bool {
        match self {
            Cell::Empty => true,
            Cell::Text(s) => s.trim().is_empty(),
            _ => false,
        }
    }

    /// The cell as display text (headers, labels, notes).
    pub fn display(&self) -> String {
        match self {
            Cell::Empty => String::new(),
            Cell::Text(s) => s.trim().to_string(),
            Cell::Number(n) => {
                if n.fract() == 0.0 && n.abs() < 1e15 {
                    format!("{}", *n as i64)
                } else {
                    format!("{n}")
                }
            }
            Cell::Bool(b) => b.to_string(),
            Cell::DateTime { days, micros } => {
                let (y, m, d) = crate::lex::civil_from_days(*days);
                if *micros == 0 {
                    format!("{y:04}-{m:02}-{d:02}")
                } else {
                    let s = micros / 1_000_000;
                    format!("{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02}", s / 3600, (s / 60) % 60, s % 60)
                }
            }
            Cell::Error(e) => e.clone(),
        }
    }
}

/// One row: its 1-based number in the sheet (the line for delimited files) and its cells from column A.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    /// 1-based row number in the sheet; for delimited files, the line the record starts on.
    pub number: u32,
    /// Cells from the first column; trailing empty cells may be missing.
    pub cells: Vec<Cell>,
}

impl Row {
    /// True when every cell is empty.
    pub fn is_blank(&self) -> bool {
        self.cells.iter().all(Cell::is_empty)
    }

    /// The cell at `col`, or `Empty` past the end.
    pub fn get(&self, col: usize) -> &Cell {
        self.cells.get(col).unwrap_or(&Cell::Empty)
    }
}

/// A rectangle of merged cells, 0-based and inclusive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Merge {
    /// First row (0-based).
    pub first_row: u32,
    /// First column (0-based).
    pub first_col: u32,
    /// Last row (0-based, inclusive).
    pub last_row: u32,
    /// Last column (0-based, inclusive).
    pub last_col: u32,
}

/// A sheet of a workbook, or the single "sheet" of a delimited file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SheetInfo {
    /// Sheet name (the file stem for delimited files).
    pub name: String,
    /// 0-based position in the workbook.
    pub index: usize,
    /// Hidden in the workbook.
    pub hidden: bool,
    /// A chart sheet or other sheet without cells.
    pub no_cells: bool,
}

/// What the reader found out about the file itself (shown in cards and warnings).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReadNotes {
    /// Decisions the reader made that could change an answer.
    pub warnings: Vec<String>,
    /// Neutral facts (detected encoding and delimiter).
    pub facts: Vec<String>,
}

/// What a row callback tells the reader.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flow {
    /// Keep reading.
    Continue,
    /// Stop reading this sheet.
    Stop,
}

/// A format the crate reads cell by cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    /// Comma- or otherwise delimited text (the delimiter is detected).
    Delimited,
    /// Excel 2007+ (`.xlsx`, `.xlsm`), streamed.
    Xlsx,
    /// Legacy Excel (`.xls`, `.xlsb`): whole sheet in memory, so size-capped.
    Xls,
    /// OpenDocument (`.ods`): whole sheet in memory, so size-capped.
    Ods,
}

impl Format {
    /// The format for a file extension (case-insensitive), if this module reads it.
    pub fn from_extension(ext: &str) -> Option<Format> {
        match ext.to_ascii_lowercase().as_str() {
            "csv" | "tsv" | "tab" | "psv" | "txt" => Some(Format::Delimited),
            "xlsx" | "xlsm" => Some(Format::Xlsx),
            "xls" | "xlsb" => Some(Format::Xls),
            "ods" => Some(Format::Ods),
            _ => None,
        }
    }
}

/// An opened file: its sheets, and a way to stream any sheet's rows (more than once).
pub trait Source {
    /// The sheets, in workbook order.
    fn sheets(&self) -> &[SheetInfo];
    /// Merged-cell rectangles of a sheet (empty where the format has none).
    fn merges(&mut self, sheet: usize) -> Result<Vec<Merge>>;
    /// Stream the rows of `sheet` to `f`, top to bottom. Blank rows may be skipped
    /// (row numbers keep the gap).
    fn scan(&mut self, sheet: usize, f: &mut dyn FnMut(Row) -> Result<Flow>) -> Result<()>;
    /// Notes about the file as a whole.
    fn notes(&self) -> ReadNotes;
}

/// Limits a reader works under.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReadLimits {
    /// Formats that load a whole sheet (xls, ods) are refused above this file size.
    pub max_whole_sheet_file_bytes: u64,
    /// Cells past this column are dropped (with a warning).
    pub max_columns: usize,
    /// A single cell longer than this is cut (with a warning).
    pub max_cell_bytes: usize,
}

impl Default for ReadLimits {
    fn default() -> Self {
        ReadLimits { max_whole_sheet_file_bytes: 32 << 20, max_columns: 1024, max_cell_bytes: 32 << 10 }
    }
}

/// Read `bytes`, a snapshot of the file at `path`, as `format`, with the same
/// readers and limits as [`open`] (the path gives only the extension and name).
pub fn open_bytes(path: &Path, bytes: Vec<u8>, format: Format, limits: ReadLimits) -> Result<Box<dyn Source>> {
    let bytes: std::sync::Arc<[u8]> = bytes.into();
    match format {
        Format::Delimited => Ok(Box::new(text::DelimitedSource::from_bytes(path, bytes, limits)?)),
        Format::Xlsx | Format::Xls | Format::Ods => {
            if format != Format::Xlsx && bytes.len() as u64 > limits.max_whole_sheet_file_bytes {
                return Err(Error::TooLarge(format!(
                    "{} bytes: this format loads a whole sheet into memory, and the ceiling is {} bytes",
                    bytes.len(),
                    limits.max_whole_sheet_file_bytes
                )));
            }
            Ok(Box::new(workbook::BytesWorkbook::from_bytes(path, bytes, format, limits)?))
        }
    }
}

/// Open `path` as `format`.
pub fn open(path: &Path, format: Format, limits: ReadLimits) -> Result<Box<dyn Source>> {
    match format {
        Format::Delimited => Ok(Box::new(text::DelimitedSource::open(path, limits)?)),
        Format::Xlsx | Format::Xls | Format::Ods => {
            if format != Format::Xlsx {
                let size = std::fs::metadata(path)?.len();
                if size > limits.max_whole_sheet_file_bytes {
                    return Err(Error::TooLarge(format!(
                        "{} bytes: this format loads a whole sheet into memory, and the ceiling is {} bytes",
                        size, limits.max_whole_sheet_file_bytes
                    )));
                }
            }
            Ok(Box::new(workbook::WorkbookSource::open(path, format, limits)?))
        }
    }
}
