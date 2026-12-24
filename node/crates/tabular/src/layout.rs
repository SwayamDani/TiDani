//! Locating tables inside a sheet, streamed.
//!
//! A sheet arrives one row at a time. The scanner looks at a bounded window
//! of rows only to find where a table starts (titles, header rows, the first
//! data rows); after that each row is either a data row of the open table,
//! a row the table skips (totals, repeated headers, single-cell notes) or
//! the end of the table. Memory is the window plus one accumulator per
//! column, whatever the sheet's length.
//!
//! Rules (README.md lists them with their reasons):
//! - Columns that are empty over the whole first window split the sheet into
//!   side-by-side tables.
//! - Leading rows with at most a third of the widest row's cells are titles.
//! - The first remaining row is the header unless it holds numbers, dates or
//!   booleans (years 1900-2100 excepted); then the table has no header.
//! - Further all-text rows are header rows while the row above has gaps
//!   (merged or spanning cells) or repeats, and the row below holds data.
//!   Upper header cells span right until the next filled cell; names join
//!   top to bottom ("2030" over "Q1" gives "2030 Q1").
//! - Blank rows do not end a table when the next row fits it (enough cells,
//!   shapes compatible with the columns so far, not an all-text row under
//!   typed columns). Otherwise the table ends and the row is looked at anew.
//! - A row labelled exactly "Total", "Subtotal", "Grand total", "Sum",
//!   "Average" (any case, optional colon) with a number is excluded; a label
//!   that only starts with "Total" is excluded when its numbers equal the
//!   sums of the rows above. Every exclusion is a warning.

use std::collections::HashMap;

use crate::infer::{shape, ColAcc, Decision, InferOptions, Shape};
use crate::read::{Cell, Merge, Row};

/// Bounds and defaults for layout detection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LayoutOptions {
    /// Rows looked at to find a table's start (and the sheet's column groups).
    pub window_rows: usize,
    /// Most header rows one table may have.
    pub max_header_rows: usize,
}

impl Default for LayoutOptions {
    fn default() -> Self {
        LayoutOptions { window_rows: 40, max_header_rows: 3 }
    }
}

/// A column of a located table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedColumn {
    /// 0-based sheet column.
    pub col: u32,
    /// SQL name: lower-case, unique within the table.
    pub name: String,
    /// Header text as written (header rows joined), or empty.
    pub display: String,
    /// Unit written in the header (`kg` from `Weight (kg)`).
    pub unit: Option<String>,
}

/// A table located in a sheet, with its type decisions.
#[derive(Debug, Clone)]
pub struct TablePlan {
    /// Columns in sheet order.
    pub columns: Vec<PlannedColumn>,
    /// One decision per column.
    pub decisions: Vec<Decision>,
    /// Header row numbers (1-based).
    pub header_rows: Vec<u32>,
    /// Title rows above the table, joined.
    pub title: Option<String>,
    /// First and last data row numbers (1-based, inclusive).
    pub first_row: u32,
    /// Last data row.
    pub last_row: u32,
    /// Rows inside `first_row..=last_row` that are not data, with the reason.
    pub skipped: Vec<(u32, String)>,
    /// Data rows.
    pub data_rows: u64,
    /// Decisions that could change an answer.
    pub warnings: Vec<String>,
    /// Text found below or beside the table (notes, footers).
    pub notes: Vec<String>,
    /// Column-group index within the sheet.
    pub group: usize,
}

/// What a sheet held.
#[derive(Debug, Clone, Default)]
pub struct SheetLayout {
    /// Tables in reading order (group by group, top to bottom).
    pub tables: Vec<TablePlan>,
    /// Text not attached to any table.
    pub notes: Vec<String>,
    /// Sheet-level warnings.
    pub warnings: Vec<String>,
}

/// Spreadsheet column letters for a 0-based index.
pub fn col_letter(mut c: u32) -> String {
    let mut s = Vec::new();
    loop {
        s.push(b'A' + (c % 26) as u8);
        if c < 26 {
            break;
        }
        c = c / 26 - 1;
    }
    s.reverse();
    String::from_utf8(s).unwrap_or_default()
}

/// SQL name for a header text.
pub fn sql_name(display: &str) -> String {
    let mut out = String::new();
    let mut last_us = true;
    for ch in display.chars().flat_map(char::to_lowercase) {
        if ch.is_alphanumeric() {
            out.push(ch);
            last_us = false;
        } else if !last_us {
            out.push('_');
            last_us = true;
        }
    }
    while out.ends_with('_') {
        out.pop();
    }
    let mut cut: String = out.chars().take(60).collect();
    while cut.ends_with('_') {
        cut.pop();
    }
    cut
}

/// Split a trailing `(unit)` or `[unit]` off a header.
pub fn split_unit(display: &str) -> (String, Option<String>) {
    let t = display.trim();
    for (open, close) in [('(', ')'), ('[', ']')] {
        if t.ends_with(close) {
            if let Some(pos) = t.rfind(open) {
                let unit = t[pos + 1..t.len() - 1].trim();
                let base = t[..pos].trim();
                if !unit.is_empty() && unit.chars().count() <= 12 && !base.is_empty() {
                    return (base.to_string(), Some(unit.to_string()));
                }
            }
        }
    }
    (t.to_string(), None)
}

fn is_year(cell: &Cell) -> bool {
    let v = match cell {
        Cell::Number(f) => Some(*f),
        Cell::Text(s) => s.trim().parse::<f64>().ok().filter(|_| s.trim().len() == 4),
        _ => None,
    };
    matches!(v, Some(f) if f.fract() == 0.0 && (1900.0..=2100.0).contains(&f))
}

fn header_like(cell: &Cell) -> bool {
    match shape(cell) {
        Shape::Blank | Shape::Text => true,
        Shape::Null => true,
        _ => is_year(cell),
    }
}

fn nonempty(row: &Row, lo: u32, hi: u32) -> usize {
    (lo..=hi).filter(|c| !row.get(*c as usize).is_empty()).count()
}

const TOTAL_EXACT: &[&str] =
    &["total", "totals", "subtotal", "sub total", "sub-total", "grand total", "sum", "average", "avg", "mean"];

fn total_label(s: &str) -> Option<bool> {
    let t = s.trim().trim_end_matches(':').trim().to_lowercase();
    if TOTAL_EXACT.contains(&t.as_str()) {
        return Some(true);
    }
    let starts = ["total ", "subtotal ", "sub-total ", "sub total ", "grand total "];
    starts.iter().any(|p| t.starts_with(p)).then_some(false)
}

/// Fills vertically merged cells in data rows with their merged value.
#[derive(Debug, Default)]
pub struct MergeFill {
    merges: Vec<Merge>,
    values: HashMap<(u32, u32), Cell>,
    /// Cells filled so far.
    pub filled: u64,
}

impl MergeFill {
    /// For the merges of one sheet.
    pub fn new(merges: Vec<Merge>) -> Self {
        MergeFill { merges, values: HashMap::new(), filled: 0 }
    }

    /// Fill `row` in place: cells under the top row of a vertical merge get its value (first column only).
    pub fn apply(&mut self, row: &mut Row) {
        if self.merges.is_empty() {
            return;
        }
        let r0 = row.number.saturating_sub(1);
        for m in &self.merges {
            if r0 == m.first_row {
                let v = row.get(m.first_col as usize).clone();
                if !v.is_empty() && m.last_row > m.first_row {
                    self.values.insert((m.first_row, m.first_col), v);
                }
            } else if r0 > m.first_row && r0 <= m.last_row {
                if let Some(v) = self.values.get(&(m.first_row, m.first_col)) {
                    let c = m.first_col as usize;
                    if row.get(c).is_empty() {
                        if row.cells.len() <= c {
                            row.cells.resize(c + 1, Cell::Empty);
                        }
                        row.cells[c] = v.clone();
                        self.filled += 1;
                    }
                }
            }
        }
        self.values.retain(|&(fr, fc), _| {
            self.merges.iter().any(|m| m.first_row == fr && m.first_col == fc && m.last_row > r0)
        });
    }

    /// The top-left column of a horizontal merge covering `(row0, col0)`, if any.
    pub fn span_start(&self, row0: u32, col0: u32) -> Option<u32> {
        self.merges
            .iter()
            .find(|m| m.first_row <= row0 && row0 <= m.last_row && m.first_col < col0 && col0 <= m.last_col)
            .map(|m| m.first_col)
    }
}

struct Detected {
    titles: Vec<String>,
    header: Vec<usize>,
    data_start: usize,
    columns: Vec<PlannedColumn>,
    warnings: Vec<String>,
    /// Leading rows that are notes; when set, nothing else is detected and the
    /// rows from `data_start` on are looked at again.
    notes: Vec<String>,
}

fn detect(buf: &[Row], lo: u32, hi_bound: Option<u32>, opts: &LayoutOptions, merges: &MergeFill) -> Option<Detected> {
    let hi_of = |r: &Row| -> u32 {
        let len = r.cells.iter().rposition(|c| !c.is_empty()).map(|p| p as u32).unwrap_or(0);
        hi_bound.map(|h| len.min(h)).unwrap_or(len)
    };
    let hi = buf.iter().map(hi_of).max()?;
    let counts: Vec<usize> = buf.iter().map(|r| nonempty(r, lo, hi)).collect();
    let wmax = *counts.iter().max()?;
    let mut i = 0;
    let mut titles = Vec::new();
    let mut notes = Vec::new();
    if wmax >= 2 {
        while i < buf.len() && counts[i] <= (wmax / 3).max(1) {
            let t: Vec<String> =
                (lo..=hi).map(|c| buf[i].get(c as usize).display()).filter(|s| !s.is_empty()).collect();
            titles.push(t.join(" "));
            // Thin rows two or more blank rows above the next row are notes (of the table before), not titles.
            if buf.get(i + 1).is_some_and(|n| n.number > buf[i].number + 2) {
                notes.append(&mut titles);
            }
            i += 1;
        }
    }
    if i >= buf.len() {
        return None;
    }
    if !notes.is_empty() {
        return Some(Detected {
            titles: Vec::new(),
            header: Vec::new(),
            data_start: i,
            columns: Vec::new(),
            warnings: Vec::new(),
            notes,
        });
    }
    let h0 = i;
    let headerless = (lo..=hi).any(|c| !header_like(buf[h0].get(c as usize)));
    let mut header = Vec::new();
    let mut warnings = Vec::new();
    if !headerless {
        header.push(h0);
        while header.len() < opts.max_header_rows {
            let r = h0 + header.len();
            let (Some(row), Some(below)) = (buf.get(r), buf.get(r + 1)) else { break };
            let above = &buf[r - 1];
            if row.number != above.number + 1 {
                break;
            }
            let all_text = (lo..=hi).all(|c| header_like(row.get(c as usize)));
            let below_typed = (lo..=hi).any(|c| {
                let s = shape(below.get(c as usize));
                matches!(s, Shape::Number | Shape::Date | Shape::Bool) && !is_year(below.get(c as usize))
            });
            let gaps = (lo..=hi).any(|c| !row.get(c as usize).is_empty() && above.get(c as usize).is_empty());
            let mut seen = std::collections::HashSet::new();
            let repeats =
                (lo..=hi).map(|c| above.get(c as usize).display()).filter(|s| !s.is_empty()).any(|s| !seen.insert(s));
            if all_text && below_typed && (gaps || repeats) {
                header.push(r);
            } else {
                break;
            }
        }
    }
    let data_start = h0 + header.len();
    if data_start >= buf.len() {
        // A header with no data under it (yet): not a table.
        return None;
    }
    // Extent: header columns plus data columns of the window's rows until a gap of 2+ rows.
    let mut used = vec![false; (hi - lo + 1) as usize];
    for &h in &header {
        for c in lo..=hi {
            if !buf[h].get(c as usize).is_empty() {
                used[(c - lo) as usize] = true;
            }
        }
    }
    let mut prev = buf[data_start].number;
    for r in &buf[data_start..] {
        if r.number > prev + 2 {
            break;
        }
        prev = r.number;
        for c in lo..=hi {
            if !r.get(c as usize).is_empty() {
                used[(c - lo) as usize] = true;
            }
        }
    }
    let first = used.iter().position(|u| *u)? as u32 + lo;
    let last = used.iter().rposition(|u| *u)? as u32 + lo;
    let mut columns = Vec::new();
    let mut ffill: Vec<String> = Vec::new();
    let mut names_seen: HashMap<String, usize> = HashMap::new();
    for c in first..=last {
        let mut parts: Vec<String> = Vec::new();
        for (k, &h) in header.iter().enumerate() {
            let row = &buf[h];
            let mut v = row.get(c as usize).display();
            if v.is_empty() {
                if let Some(c1) = merges.span_start(row.number - 1, c) {
                    v = row.get(c1 as usize).display();
                } else if k + 1 < header.len() && !buf[*header.last().unwrap_or(&h)].get(c as usize).is_empty() {
                    if let Some(c1) = (first..c).rev().find(|cc| !row.get(*cc as usize).is_empty()) {
                        v = row.get(c1 as usize).display();
                        let note =
                            format!("header '{}' (row {}) assumed to span to column {}", v, row.number, col_letter(c));
                        ffill.push(note);
                    }
                }
            }
            if !v.is_empty() && parts.last() != Some(&v) {
                parts.push(v);
            }
        }
        let display = parts.join(" ");
        let (base, unit) = split_unit(&display);
        let unit_in_name = unit.as_deref().filter(|u| u.chars().any(char::is_alphanumeric));
        let mut name = sql_name(&match unit_in_name {
            Some(u) => format!("{base} {u}"),
            None => base.clone(),
        });
        if name.is_empty() {
            name = format!("column_{}", col_letter(c).to_lowercase());
        }
        let n = names_seen.entry(name.clone()).or_insert(0);
        *n += 1;
        if *n > 1 {
            let mut k = *n;
            let mut candidate = format!("{name}_{k}");
            while names_seen.contains_key(&candidate) {
                k += 1;
                candidate = format!("{name}_{k}");
            }
            warnings.push(format!("two columns are both named '{name}'; column {} is '{candidate}'", col_letter(c)));
            names_seen.insert(candidate.clone(), 1);
            name = candidate;
        }
        columns.push(PlannedColumn { col: c, name, display, unit });
    }
    if headerless {
        warnings.push("no header row found; columns are named by their letter".into());
    }
    if !ffill.is_empty() {
        let n = ffill.len();
        let mut w = ffill.into_iter().take(3).collect::<Vec<_>>().join("; ");
        if n > 3 {
            w.push_str(&format!("; and {} more", n - 3));
        }
        warnings.push(format!("multi-row header without merged cells: {w}"));
    }
    if header.len() > 1 {
        warnings.push(format!(
            "header spans rows {}-{}; column names join them top to bottom",
            buf[header[0]].number,
            buf[*header.last().unwrap_or(&0)].number
        ));
    }
    Some(Detected { titles, header, data_start, columns, warnings, notes: Vec::new() })
}

struct TableBuilder {
    plan: TablePlan,
    accs: Vec<ColAcc>,
    last_number: u32,
    pending_blank: u32,
    blank_inside: Vec<u32>,
    outside: u64,
    lo: u32,
    hi: u32,
    header_names: Vec<String>,
    sums_since_total: Vec<f64>,
    sums_all: Vec<f64>,
}

enum Accept {
    Taken,
    Ended(Row),
}

fn num_value(cell: &Cell) -> Option<f64> {
    match cell {
        Cell::Number(f) => Some(*f),
        Cell::Text(s) => crate::lex::lex_number(s.trim()).and_then(|n| n.value(false)).map(|v| v.value),
        _ => None,
    }
}

impl TableBuilder {
    fn new(d: Detected, buf: &[Row], group: usize) -> Self {
        let lo = d.columns.first().map(|c| c.col).unwrap_or(0);
        let hi = d.columns.last().map(|c| c.col).unwrap_or(0);
        let header_rows: Vec<u32> = d.header.iter().map(|&i| buf[i].number).collect();
        let header_names = d.columns.iter().map(|c| c.display.to_lowercase()).collect();
        let n = d.columns.len();
        let last_number = header_rows.last().copied().unwrap_or(buf[d.data_start].number.saturating_sub(1));
        let title = (!d.titles.is_empty()).then(|| d.titles.join(" / "));
        TableBuilder {
            plan: TablePlan {
                columns: d.columns,
                decisions: Vec::new(),
                header_rows,
                title,
                first_row: 0,
                last_row: 0,
                skipped: Vec::new(),
                data_rows: 0,
                warnings: d.warnings,
                notes: Vec::new(),
                group,
            },
            accs: vec![ColAcc::default(); n],
            last_number,
            pending_blank: 0,
            blank_inside: Vec::new(),
            outside: 0,
            lo,
            hi,
            header_names,
            sums_since_total: vec![0.0; n],
            sums_all: vec![0.0; n],
        }
    }

    fn fits(&self, row: &Row) -> bool {
        let ncols = self.plan.columns.len();
        let filled = self.plan.columns.iter().filter(|c| !row.get(c.col as usize).is_empty()).count();
        if filled * 2 < ncols.max(1) {
            return false;
        }
        let typed_cols = self
            .accs
            .iter()
            .filter(|a| matches!(a.settled_shape(), Some(Shape::Number | Shape::Date | Shape::Bool)))
            .count();
        let all_text =
            self.plan.columns.iter().all(|c| matches!(shape(row.get(c.col as usize)), Shape::Text | Shape::Blank));
        if typed_cols > 0 && all_text {
            return false;
        }
        self.plan.columns.iter().zip(&self.accs).all(|(c, a)| {
            let s = shape(row.get(c.col as usize));
            match (a.settled_shape(), s) {
                (_, Shape::Blank | Shape::Null) => true,
                (Some(Shape::Number), Shape::Number)
                | (Some(Shape::Date), Shape::Date)
                | (Some(Shape::Bool), Shape::Bool) => true,
                (Some(Shape::Number | Shape::Date | Shape::Bool), _) => false,
                _ => true,
            }
        })
    }

    fn accept(&mut self, row: Row) -> Accept {
        if row.is_blank() {
            self.pending_blank += 1;
            return Accept::Taken;
        }
        let gap = row.number.saturating_sub(self.last_number + 1).max(self.pending_blank);
        if gap > 0 && self.plan.data_rows > 0 && !self.fits(&row) {
            return Accept::Ended(row);
        }
        if gap > 0 && self.plan.data_rows > 0 {
            for b in (self.last_number + 1)..row.number {
                if self.blank_inside.len() < 1000 {
                    self.blank_inside.push(b);
                }
            }
        }
        // An all-text row under typed columns right after the data, with no blank: a new table's header.
        self.pending_blank = 0;
        let number = row.number;
        let cells: Vec<&Cell> = self.plan.columns.iter().map(|c| row.get(c.col as usize)).collect();
        for (i, c) in row.cells.iter().enumerate() {
            if ((i as u32) < self.lo || (i as u32) > self.hi) && !c.is_empty() {
                self.outside += 1;
            }
        }
        if self.plan.first_row == 0 {
            self.plan.first_row = number;
        }
        self.last_number = number;
        self.plan.last_row = number;
        let filled = cells.iter().filter(|c| !c.is_empty()).count();
        // Repeated header row.
        let matches_header = cells
            .iter()
            .zip(&self.header_names)
            .filter(|(c, h)| !h.is_empty() && c.display().to_lowercase() == **h)
            .count();
        let named = self.header_names.iter().filter(|h| !h.is_empty()).count();
        if named >= 2 && matches_header * 10 >= named * 8 {
            self.plan.skipped.push((number, "repeated header row".into()));
            return Accept::Taken;
        }
        // Totals and summary rows.
        let label = cells.iter().find(|c| !c.is_empty()).filter(|c| shape(c) == Shape::Text).map(|c| c.display());
        let has_number = cells.iter().any(|c| shape(c) == Shape::Number);
        if let (Some(label), true) = (&label, has_number) {
            if let Some(exact) = total_label(label) {
                let matches_sum = |sums: &[f64]| {
                    let mut any = false;
                    let ok = cells.iter().zip(sums).zip(&self.accs).all(|((c, s), a)| match num_value(c) {
                        Some(v) if a.is_numeric() => {
                            any = true;
                            (v - s).abs() <= 1e-6 * s.abs().max(1.0)
                        }
                        _ => true,
                    });
                    ok && any
                };
                let sums_match = matches_sum(&self.sums_since_total) || matches_sum(&self.sums_all);
                if exact || sums_match {
                    let why = if sums_match {
                        "equals the sum of the rows above"
                    } else {
                        "does not equal the sum of the rows above"
                    };
                    self.plan.skipped.push((number, format!("summary row '{label}' ({why})")));
                    self.sums_since_total.iter_mut().for_each(|s| *s = 0.0);
                    return Accept::Taken;
                }
            }
        }
        // A single text cell in a wide table: a note or a section label.
        if self.plan.columns.len() >= 3 && filled == 1 && label.is_some() {
            self.plan.skipped.push((number, format!("single-cell row '{}'", label.unwrap_or_default())));
            return Accept::Taken;
        }
        for (i, c) in cells.iter().enumerate() {
            self.accs[i].add(c);
            if let Some(v) = num_value(c) {
                self.sums_since_total[i] += v;
                self.sums_all[i] += v;
            }
        }
        self.plan.data_rows += 1;
        Accept::Taken
    }

    fn finish(mut self, infer: &InferOptions) -> TablePlan {
        // Trailing skipped rows past the last data row belong to nothing; keep last_row at the last data row.
        let mut decisions = Vec::with_capacity(self.accs.len());
        for (c, a) in self.plan.columns.iter().zip(&self.accs) {
            decisions.push(a.decide(&c.name, infer));
        }
        let mut w = std::mem::take(&mut self.plan.warnings);
        for d in &decisions {
            w.extend(d.warnings.iter().cloned());
        }
        let summaries: Vec<&(u32, String)> =
            self.plan.skipped.iter().filter(|(_, r)| r.starts_with("summary")).collect();
        if !summaries.is_empty() {
            let ex: Vec<String> = summaries.iter().take(3).map(|(n, r)| format!("row {n}: {r}")).collect();
            w.push(format!("{} total/summary rows excluded ({})", summaries.len(), ex.join("; ")));
        }
        let other: Vec<&(u32, String)> = self.plan.skipped.iter().filter(|(_, r)| !r.starts_with("summary")).collect();
        if !other.is_empty() {
            let ex: Vec<String> = other.iter().take(3).map(|(n, r)| format!("row {n}: {r}")).collect();
            w.push(format!("{} rows inside the table skipped ({})", other.len(), ex.join("; ")));
        }
        if !self.blank_inside.is_empty() {
            let ex: Vec<String> = self.blank_inside.iter().take(5).map(|n| n.to_string()).collect();
            w.push(format!(
                "{} blank rows inside the table did not split it (rows {})",
                self.blank_inside.len(),
                ex.join(", ")
            ));
        }
        if self.outside > 0 {
            w.push(format!("{} cells beside the table's columns were ignored", self.outside));
        }
        self.plan.decisions = decisions;
        self.plan.warnings = w;
        self.plan
    }
}

enum GroupState {
    Seeking(Vec<Row>),
    InTable(Box<TableBuilder>),
}

struct GroupScanner {
    index: usize,
    lo: u32,
    hi: Option<u32>,
    state: GroupState,
    done: Vec<TablePlan>,
    notes: Vec<String>,
}

impl GroupScanner {
    fn push(&mut self, row: Row, opts: &LayoutOptions, merges: &MergeFill, infer: &InferOptions, last: bool) {
        let mut queue = std::collections::VecDeque::new();
        queue.push_back(row);
        self.drain(&mut queue, opts, merges, infer, last);
    }

    fn drain(
        &mut self,
        queue: &mut std::collections::VecDeque<Row>,
        opts: &LayoutOptions,
        merges: &MergeFill,
        infer: &InferOptions,
        last: bool,
    ) {
        loop {
            let state = std::mem::replace(&mut self.state, GroupState::Seeking(Vec::new()));
            match state {
                GroupState::InTable(mut t) => {
                    let Some(row) = queue.pop_front() else {
                        self.state = GroupState::InTable(t);
                        return;
                    };
                    match t.accept(row) {
                        Accept::Taken => self.state = GroupState::InTable(t),
                        Accept::Ended(row) => {
                            self.done.push(t.finish(infer));
                            queue.push_front(row);
                            self.state = GroupState::Seeking(Vec::new());
                        }
                    }
                }
                GroupState::Seeking(mut buf) => {
                    while let Some(row) = queue.pop_front() {
                        if !row.is_blank() {
                            buf.push(row);
                        }
                        if buf.len() >= opts.window_rows {
                            break;
                        }
                    }
                    let full = buf.len() >= opts.window_rows;
                    if !full && !(last && queue.is_empty()) {
                        self.state = GroupState::Seeking(buf);
                        return;
                    }
                    if buf.is_empty() {
                        return;
                    }
                    match detect(&buf, self.lo, self.hi, opts, merges) {
                        Some(d) if !d.notes.is_empty() => {
                            match self.done.last_mut() {
                                Some(t) => t.notes.extend(d.notes),
                                None => self.notes.extend(d.notes),
                            }
                            for r in buf.into_iter().skip(d.data_start).rev() {
                                queue.push_front(r);
                            }
                        }
                        Some(d) => {
                            let start = d.data_start;
                            let t = TableBuilder::new(d, &buf, self.index);
                            self.state = GroupState::InTable(Box::new(t));
                            for r in buf.into_iter().skip(start).rev() {
                                queue.push_front(r);
                            }
                        }
                        None => {
                            // Only notes (or a header with nothing under it): attach as notes.
                            let text: Vec<String> = buf
                                .iter()
                                .map(|r| {
                                    r.cells
                                        .iter()
                                        .map(Cell::display)
                                        .filter(|s| !s.is_empty())
                                        .collect::<Vec<_>>()
                                        .join(" ")
                                })
                                .collect();
                            match self.done.last_mut() {
                                Some(t) => t.notes.extend(text),
                                None => self.notes.extend(text),
                            }
                            if !queue.is_empty() || !last {
                                continue;
                            }
                            return;
                        }
                    }
                }
            }
            if queue.is_empty() && !last {
                return;
            }
            if queue.is_empty() {
                if let GroupState::InTable(_) = self.state {
                    return;
                }
            }
        }
    }

    fn finish(
        mut self,
        opts: &LayoutOptions,
        merges: &MergeFill,
        infer: &InferOptions,
    ) -> (Vec<TablePlan>, Vec<String>) {
        let mut q = std::collections::VecDeque::new();
        self.drain(&mut q, opts, merges, infer, true);
        if let GroupState::InTable(t) = std::mem::replace(&mut self.state, GroupState::Seeking(Vec::new())) {
            self.done.push(t.finish(infer));
        }
        (self.done, self.notes)
    }
}

/// Streams one sheet's rows and locates its tables.
pub struct SheetScanner {
    opts: LayoutOptions,
    infer: InferOptions,
    merges: MergeFill,
    planning: Option<Vec<Row>>,
    groups: Vec<GroupScanner>,
}

/// Column groups over a window of rows: runs of used columns separated by unused ones.
pub fn column_groups(rows: &[Row]) -> Vec<(u32, Option<u32>)> {
    let width = rows.iter().map(|r| r.cells.len()).max().unwrap_or(0);
    let used: Vec<bool> = (0..width).map(|c| rows.iter().any(|r| !r.get(c).is_empty())).collect();
    let mut starts = Vec::new();
    let mut prev = false;
    for (c, u) in used.iter().enumerate() {
        if *u && !prev {
            starts.push(c as u32);
        }
        prev = *u;
    }
    if starts.is_empty() {
        return vec![(0, None)];
    }
    // Group i covers from its first column to just before the next group.
    let mut groups = Vec::new();
    for (i, s) in starts.iter().enumerate() {
        let lo = if i == 0 { 0 } else { *s };
        let hi = starts.get(i + 1).map(|n| n - 1);
        groups.push((lo, hi));
    }
    groups
}

fn restrict(row: &Row, lo: u32, hi: Option<u32>) -> Row {
    let mut cells = row.cells.clone();
    if let Some(h) = hi {
        cells.truncate(h as usize + 1);
    }
    for c in cells.iter_mut().take(lo as usize) {
        *c = Cell::Empty;
    }
    Row { number: row.number, cells }
}

impl SheetScanner {
    /// A scanner for one sheet with its merged cells.
    pub fn new(opts: LayoutOptions, infer: InferOptions, merges: Vec<Merge>) -> Self {
        SheetScanner { opts, infer, merges: MergeFill::new(merges), planning: Some(Vec::new()), groups: Vec::new() }
    }

    /// The column groups chosen (after the first window), for pass 2.
    pub fn groups(&self) -> Vec<(u32, Option<u32>)> {
        self.groups.iter().map(|g| (g.lo, g.hi)).collect()
    }

    fn plan(&mut self) {
        if let Some(buf) = self.planning.take() {
            let nonblank: Vec<Row> = buf.iter().filter(|r| !r.is_blank()).cloned().collect();
            self.groups = column_groups(&nonblank)
                .into_iter()
                .enumerate()
                .map(|(index, (lo, hi))| GroupScanner {
                    index,
                    lo,
                    hi,
                    state: GroupState::Seeking(Vec::new()),
                    done: Vec::new(),
                    notes: Vec::new(),
                })
                .collect();
            for row in buf {
                self.feed(row);
            }
        }
    }

    fn feed(&mut self, row: Row) {
        let single = self.groups.len() == 1;
        for g in &mut self.groups {
            let r = if single { row.clone() } else { restrict(&row, g.lo, g.hi) };
            g.push(r, &self.opts, &self.merges, &self.infer, false);
        }
    }

    /// One row, in order.
    pub fn push(&mut self, mut row: Row) {
        self.merges.apply(&mut row);
        if let Some(buf) = &mut self.planning {
            buf.push(row);
            if buf.iter().filter(|r| !r.is_blank()).count() >= self.opts.window_rows {
                self.plan();
            }
            return;
        }
        self.feed(row);
    }

    /// The sheet's tables.
    pub fn finish(mut self) -> (SheetLayout, Vec<(u32, Option<u32>)>) {
        self.plan();
        let groups = self.groups();
        let mut out = SheetLayout::default();
        let filled = self.merges.filled;
        for g in self.groups {
            let (tables, notes) = g.finish(&self.opts, &self.merges, &self.infer);
            out.tables.extend(tables);
            out.notes.extend(notes);
        }
        if filled > 0 {
            out.warnings.push(format!("{filled} cells of vertically merged ranges were filled with the merged value"));
        }
        (out, groups)
    }
}

/// Pass 2: which table (index into the sheet's tables) a row belongs to, per group.
pub struct Router {
    groups: Vec<(u32, Option<u32>)>,
    /// (group, first_row, last_row, skipped rows sorted)
    tables: Vec<(usize, u32, u32, Vec<u32>)>,
    /// Merge filling, identical to pass 1.
    pub merges: MergeFill,
}

impl Router {
    /// For a sheet's layout and groups.
    pub fn new(layout: &SheetLayout, groups: Vec<(u32, Option<u32>)>, merges: Vec<Merge>) -> Self {
        let tables = layout
            .tables
            .iter()
            .map(|t| {
                let mut s: Vec<u32> = t.skipped.iter().map(|(n, _)| *n).collect();
                s.sort_unstable();
                (t.group, t.first_row, t.last_row, s)
            })
            .collect();
        Router { groups, tables, merges: MergeFill::new(merges) }
    }

    /// From saved decisions: per table its group, first and last data row and
    /// the rows inside that range that are not data (any order).
    pub fn from_parts(
        groups: Vec<(u32, Option<u32>)>,
        tables: Vec<(usize, u32, u32, Vec<u32>)>,
        merges: Vec<Merge>,
    ) -> Self {
        let tables = tables
            .into_iter()
            .map(|(g, first, last, mut s)| {
                s.sort_unstable();
                (g, first, last, s)
            })
            .collect();
        Router { groups, tables, merges: MergeFill::new(merges) }
    }

    /// The tables `row` is a data row of (at most one per group), with the row restricted to that group.
    pub fn route(&mut self, mut row: Row) -> Vec<(usize, Row)> {
        self.merges.apply(&mut row);
        if row.is_blank() {
            return Vec::new();
        }
        let mut out = Vec::new();
        let single = self.groups.len() == 1;
        for (ti, (g, first, last, skipped)) in self.tables.iter().enumerate() {
            if row.number < *first || row.number > *last || skipped.binary_search(&row.number).is_ok() {
                continue;
            }
            let (lo, hi) = self.groups[*g];
            let r = if single { row.clone() } else { restrict(&row, lo, hi) };
            if !r.is_blank() {
                out.push((ti, r));
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn rows(grid: &[&[&str]]) -> Vec<Row> {
        grid.iter()
            .enumerate()
            .map(|(i, r)| Row {
                number: i as u32 + 1,
                cells: r.iter().map(|s| if s.is_empty() { Cell::Empty } else { Cell::Text(s.to_string()) }).collect(),
            })
            .collect()
    }

    fn layout(grid: &[&[&str]]) -> SheetLayout {
        let mut s = SheetScanner::new(LayoutOptions::default(), InferOptions::default(), Vec::new());
        for r in rows(grid) {
            s.push(r);
        }
        s.finish().0
    }

    fn names(t: &TablePlan) -> Vec<&str> {
        t.columns.iter().map(|c| c.name.as_str()).collect()
    }

    #[test]
    fn titles_blank_rows_and_totals() {
        let l = layout(&[
            &["Quarterly report"],
            &["Prepared by finance"],
            &[],
            &["Department", "Headcount", "Cost"],
            &["Finance", "12", "840000"],
            &["Sales", "23", "1650000"],
            &[],
            &["IT", "17", "1420000"],
            &["Total", "52", "3910000"],
            &[],
            &["Source: HR system, 2031"],
        ]);
        assert_eq!(l.tables.len(), 1);
        let t = &l.tables[0];
        assert_eq!(t.title.as_deref(), Some("Quarterly report / Prepared by finance"));
        assert_eq!(names(t), ["department", "headcount", "cost"]);
        assert_eq!(t.data_rows, 3);
        assert_eq!(t.skipped.len(), 1);
        assert!(t.skipped[0].1.contains("equals the sum"));
        assert_eq!(t.notes, ["Source: HR system, 2031"]);
        assert!(t.warnings.iter().any(|w| w.contains("1 total/summary rows excluded")));
        assert!(t.warnings.iter().any(|w| w.contains("blank rows inside")));
    }

    #[test]
    fn multi_row_header() {
        let l = layout(&[
            &["", "2030", "", "2031", ""],
            &["Region", "Q1", "Q2", "Q1", "Q2"],
            &["North", "1", "2", "3", "4"],
            &["South", "5", "6", "7", "8"],
        ]);
        let t = &l.tables[0];
        assert_eq!(names(t), ["region", "2030_q1", "2030_q2", "2031_q1", "2031_q2"]);
        assert_eq!(t.header_rows, [1, 2]);
        assert!(t.warnings.iter().any(|w| w.contains("without merged cells")));
    }

    #[test]
    fn stacked_and_side_by_side() {
        let l = layout(&[
            &["Item", "Qty", "", "City", "Pop"],
            &["a", "1", "", "X", "10"],
            &["b", "2", "", "Y", "20"],
            &[],
            &[],
            &["Code", "Price"],
            &["k1", "1.5"],
            &["k2", "2.5"],
        ]);
        assert_eq!(l.tables.len(), 3, "{:?}", l.tables.iter().map(names).collect::<Vec<_>>());
        assert_eq!(names(&l.tables[0]), ["item", "qty"]);
        assert_eq!(names(&l.tables[1]), ["code", "price"]);
        assert_eq!(names(&l.tables[2]), ["city", "pop"]);
    }

    #[test]
    fn units_and_duplicates() {
        let l = layout(&[&["Weight (kg)", "Cost ($)", "Cost ($)", ""], &["1", "2", "3", "4"]]);
        let t = &l.tables[0];
        assert_eq!(names(t), ["weight_kg", "cost", "cost_2", "column_d"]);
        assert_eq!(t.columns[0].unit.as_deref(), Some("kg"));
        assert_eq!(t.columns[1].unit.as_deref(), Some("$"));
    }

    #[test]
    fn headerless() {
        let l = layout(&[&["1", "2"], &["3", "4"]]);
        assert_eq!(names(&l.tables[0]), ["column_a", "column_b"]);
        assert_eq!(l.tables[0].data_rows, 2);
    }

    #[test]
    fn letters() {
        assert_eq!(col_letter(0), "A");
        assert_eq!(col_letter(25), "Z");
        assert_eq!(col_letter(26), "AA");
        assert_eq!(col_letter(701), "ZZ");
        assert_eq!(col_letter(702), "AAA");
    }
}
